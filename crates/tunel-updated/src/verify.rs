//! Verification of a phone's deploy approval against the updater's own
//! records. An error here would let a resident turn bytes it staged itself
//! into a root-installed deploy.
//!
//! [`verify_deploy`] takes the payload of a `deploy_response` frame whose outer
//! signature `tunneld` has already verified, and accepts it only as a current,
//! unused approval of the bundle this process holds in quarantine. Every value
//! in the payload is a claim that is compared with this process's
//! [`crate::store::Store`].
//!
//! ## The payload shape this module reads
//!
//! `proto::update::TunToUpdater::Response::payload` carries the whole outer
//! payload unnarrowed, because the updater re-parses it and verifies the
//! *inner* signature itself. This module accepts the shape documented by
//! [`proto::update::DeployResponseInner`]:
//!
//! ```json
//! {
//!   "action": "deploy",
//!   "request_id": "<32 lowercase hex characters>",
//!   "bundle_sha256": "<64 lowercase hex characters>",
//!   "serial": 3,
//!   "deploy_sig": "<base64 ed25519 signature, standard alphabet>"
//! }
//! ```
//!
//! `deploy_sig` is an ed25519 signature over the output of
//! [`proto::update::deploy_inner_string`], base64-encoded as
//! [`proto::identity::signed_body`] encodes one. The fields `action`,
//! `request_id` and `bundle_sha256` are in the payload only so the phone can
//! show the operator what it signs. Most of the comparisons against the store's
//! record run before the signature check. Pinned signer keys
//! ([`crate::store::Store::pinned_signers`]) are lowercase hex and are
//! validated with [`proto::identity::normalize_sign_pub`].
//!
//! ## The signed message is rebuilt from the store
//!
//! **The message passed to the signature check is
//! [`proto::update::deploy_inner_string`] built from this process's
//! [`crate::store::StagedMeta`] and [`crate::store::Store::peek_next_serial`],
//! never from the three values in the payload.** Building it from the payload
//! would verify a signature over whatever the device claimed: every test would
//! still pass, and the approval would no longer be bound to the bundle in
//! quarantine.
//!
//! The explicit `bundle_sha256` and `serial` comparisons
//! ([`VerifyError::HashMismatch`], [`VerifyError::SerialMismatch`]) enforce the
//! same binding a second, independent way. Each covers a case the other does
//! not:
//!
//! * A claim altered *after* an honest signature was computed over the correct
//!   values still has a valid `deploy_sig`, because the rebuilt message never
//!   reads the altered field. Only the explicit comparison refuses it.
//! * An honest but stale signature, replayed after the store's record for that
//!   `request_id` has changed (a re-stage under a freed id, which `Store`'s
//!   module doc allows), is refused by both: the explicit comparison finds a
//!   claim that differs from the current record, and the old signature does not
//!   cover the rebuilt message.
//!
//! Once the explicit comparisons pass, the claimed and recorded values are
//! equal (the `store.pending()` match has already required the same
//! `request_id`), so the rebuilt message is the same whether it reads the
//! claimed values or the recorded ones.
//! It still reads the store's values, so the signature is always checked
//! against the record the guards were checked against, whatever order the
//! guards run in. Together the two checks refuse a deploy when its request id,
//! bundle hash or serial differs from the value shown and signed on the phone.
//! `crates/tunel-updated/tests/verify.rs` tests each check in isolation.
//!
//! ## A request is marked used in `log.jsonl`, not in `Store`
//!
//! `Store`'s at-most-one-pending check does not make a `request_id`
//! single-use, and `Store` keeps no record of ids it has seen (its module doc
//! says so). This module records use with a
//! [`crate::store::LogEvent::Approved`] entry in `log.jsonl`, appended by the
//! successful [`verify_deploy`] call itself. A second call with the same
//! payload, even a validly signed one, finds that entry and is refused with
//! [`VerifyError::RequestSpent`] before the pending stage is looked up, so the
//! refusal holds whether or not [`crate::store::Store::consume_pending`] has
//! run.
//!
//! **A successful `verify_deploy` therefore writes to the log, and every call
//! runs inside [`Store::with_log_gate`] for its whole body.** Without the gate,
//! two threads sharing one `Arc<Store>` and calling `verify_deploy` with the
//! same valid payload at the same instant both returned `Ok` in 20 runs out of
//! 20: both read "not yet approved" before either appended `Approved`. The gate
//! covers the pending lookup and the signature check as well as the read and
//! the append, because those steps must run against the same log contents the
//! append changes. Separately, `Store::append_log` writes the line and its
//! newline in one `write_all` call. Written as two calls, concurrent appends
//! interleaved into one unparseable line in 3 runs out of 40, `log_entries`
//! skipped that line, and a later sequential call with the same payload
//! returned `Ok` again. The gate orders the check-then-append sequences, and the
//! single write keeps one entry's bytes from being split by another writer.
//! Without the gate, concurrent calls can both approve one request. Without
//! the single write, concurrent appends can split one log line.
//!
//! ## Every refusal is written to `log.jsonl`
//!
//! Every `Err` from [`verify_deploy`] passes through [`record_refusal`], which
//! appends a [`crate::store::LogEvent::Refused`] entry and emits a
//! `tracing::warn!`, so an operator has a record of forged `deploy_response`s.
//! The entry carries the `request_id` and `bundle_sha256` the payload claimed,
//! read without validation (an empty string when the field is not a string),
//! and a `detail` holding the refusal's `Display` text. A failure to append
//! that entry does not change the returned error, so a logging failure is never
//! reported in place of the actual refusal reason. The append runs inside the
//! same [`Store::with_log_gate`] section as the rest of the call, though the
//! `Refused` entry does not need that exclusion.
//!
//! ## Wall-clock expiry is a backstop to the monotonic sweep
//!
//! `StagedMeta::expires_at` is wall-clock time, and `stage.rs`'s module doc
//! explains why expiry must not be decided repeatedly against the wall clock
//! (an NTP step in either direction). Expiry is enforced by `sweep_due` in
//! `stage.rs`, which tracks a monotonic [`std::time::Instant`] per stage and
//! clears `Store`'s pending slot. By the time an expired stage's `request_id`
//! reaches this function, `Store::pending` normally no longer returns it.
//!
//! This function has no monotonic deadline: its arguments are `(&Store,
//! &Value)`, and the deadline lives in `stage.rs`'s in-process `Shared`
//! state. [`VerifyError::Expired`] is therefore a wall-clock check for the
//! interval between a stage expiring and the next sweep (`SWEEP_INTERVAL` in
//! `stage.rs`). A backward NTP step can make it accept slightly after the
//! monotonic deadline, and a forward step can make it refuse slightly early.
//! Each misjudgment is limited to that interval, and outside it the sweep
//! decides.
//!
//! ## Strict verification, and why `BadEncoding` is not `BadSignature`
//!
//! Signatures are checked with [`ed25519_dalek::VerifyingKey::verify_strict`],
//! never the non-strict [`ed25519_dalek::Verifier::verify`]. With the ed25519
//! identity point (`01` followed by 31 zero bytes) pinned as a signer, a fixed
//! 64-byte constant presented as `deploy_sig` passed the non-strict check for
//! any message, with no signature computed. `verify_strict` also rejects a
//! small-order `R` or public key, which refuses that signature.
//! `reject_weak_signer_key` in `crates/tunel-updated/src/store.rs` separately
//! refuses such a key when it would be pinned. [`VerifyError::BadEncoding`] is
//! separate from [`VerifyError::BadSignature`] because a `deploy_sig` that is
//! not valid base64, or does not decode to 64 bytes, is an encoding fault on
//! the phone rather than a cryptographic failure. One variant for both would
//! point whoever debugs the refusal at the signature instead of the encoding.

use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::Value;

use proto::identity::normalize_sign_pub;
use proto::update::{deploy_inner_string, deploy_reason, DeployTarget, SHA256_HEX_LEN};

use crate::store::{LogEntry, LogEvent, SignerKey, StagedMeta, Store};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// The plain-text `action` field of the payload. It differs from
/// [`proto::update::DEPLOY_INNER_ACTION`], which is the action inside the
/// signed bytes.
const DEPLOY_ACTION: &str = "deploy";

/// Length of a `request_id` in hex, which `stage::mint_request_id` mints.
pub(crate) const REQUEST_ID_HEX_LEN: usize = 32;

/// A verified approval, built from this process's [`StagedMeta`] and
/// [`Store::peek_next_serial`], never from the payload. The card handler uses
/// it to mint the same serial, consume the pending bundle and build the
/// install plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDeploy {
    pub request_id: String,
    pub bundle_sha256: String,
    /// The value [`Store::peek_next_serial`] returned during verification. It
    /// is read, not minted, so a later [`Store::next_serial`] may differ. The
    /// card handler holds its process-wide install gate across verification
    /// and minting, is the only `next_serial` caller, and refuses a mismatch
    /// before consuming or installing anything.
    pub serial: u64,
    /// The targets [`crate::bundle::validate_bundle`] recorded at staging, so
    /// building the install plan does not reopen the bundle.
    pub targets: Vec<DeployTarget>,
}

/// Why a `deploy_response` was refused. Each variant is a separate reason
/// for the operator, and the module doc explains why several of them cannot
/// be merged.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum VerifyError {
    /// The payload is not a JSON object, or a required field is missing or
    /// of the wrong JSON type. `field` is one of this module's fixed field
    /// names, never text taken from the payload.
    #[error("payload field {field:?} is missing or the wrong type")]
    Malformed { field: &'static str },
    /// `request_id` or `bundle_sha256` is a string but not lowercase hex of
    /// the expected length. Unlike [`Self::Malformed`], the JSON type is
    /// correct and the content is wrong.
    #[error("payload field {field:?} is not the expected hex shape")]
    WrongShape { field: &'static str },
    #[error("payload action is not {DEPLOY_ACTION:?}")]
    WrongAction,
    /// No signer key is pinned. An empty list refuses every deploy and is
    /// never treated as unprovisioned with any key accepted (see
    /// `Store::pinned_signers`).
    #[error("No signer key is pinned. Nothing can verify a deploy approval.")]
    NoPinnedSigner,
    /// `request_id` names neither the pending stage nor a request recorded
    /// as approved. A recorded one is [`Self::RequestSpent`] instead.
    #[error("request_id does not name a pending or previously approved stage")]
    NoSuchRequest,
    /// `log.jsonl` already records `request_id` as approved or installed.
    /// This refuses a replayed `deploy_response` whether or not the pending
    /// slot has been consumed.
    #[error("This request was already approved once. An approval is single-use.")]
    RequestSpent,
    /// The claimed `bundle_sha256` differs from the hash this process
    /// computed while staging. The module doc explains why this is compared
    /// explicitly as well as covered by the signature.
    #[error("payload's claimed bundle_sha256 does not match the quarantined bundle")]
    HashMismatch,
    /// The claimed `serial` differs from [`Store::peek_next_serial`], for
    /// the reason given at [`Self::HashMismatch`].
    #[error("payload's claimed serial does not match the store's current serial")]
    SerialMismatch,
    /// The pending stage's `expires_at` is at or before now. The module doc
    /// explains why this wall-clock check only backs up the monotonic sweep.
    #[error("the stage's approval window has closed")]
    Expired,
    /// `deploy_sig` is not valid base64 or does not decode to 64 bytes. The
    /// module doc's "Strict verification" section explains why this is
    /// separate from [`Self::BadSignature`].
    #[error("payload field {field:?} did not decode as a 64-byte signature")]
    BadEncoding { field: &'static str },
    /// `deploy_sig` decoded but no pinned key verifies it, with
    /// [`ed25519_dalek::VerifyingKey::verify_strict`], over
    /// [`proto::update::deploy_inner_string`] rebuilt from the store's record.
    #[error("the inner signature does not verify against any pinned signer key")]
    BadSignature,
    /// A `Store` read or write failed (an I/O error reading `log.jsonl`, a
    /// corrupt `serial` counter file), so the approval could not be checked.
    /// This includes a failure to write the `Approved` entry after every
    /// check passed, which must not be returned as a successful verification.
    ///
    /// **The wrapped text is an `anyhow` error's `Display` output and can
    /// contain this process's filesystem paths, the store's root in
    /// particular.** It is the only variant carrying non-static text, and it
    /// must never be forwarded to a device. `safe_refusal_message` in
    /// `crate::card`, used by `run_response` on a `card.sock` connection,
    /// forwards every other variant's text to the phone and replaces this
    /// one with a generic message. The full text is logged only by this
    /// process.
    #[error("the store could not be read or written: {0}")]
    StoreError(String),
}

impl VerifyError {
    /// The closed word a `refused` result carries for this refusal, so a
    /// device draws its own sentence rather than this error's text.
    pub fn reason_word(&self) -> &'static str {
        match self {
            Self::Expired => deploy_reason::EXPIRED,
            Self::RequestSpent => deploy_reason::ALREADY_USED,
            Self::NoSuchRequest => deploy_reason::NOT_WAITING,
            Self::BadSignature | Self::NoPinnedSigner => deploy_reason::KEY_NOT_TRUSTED,
            Self::Malformed { .. }
            | Self::WrongShape { .. }
            | Self::WrongAction
            | Self::BadEncoding { .. } => deploy_reason::INVALID,
            Self::HashMismatch | Self::SerialMismatch => deploy_reason::MISMATCH,
            Self::StoreError(_) => deploy_reason::INTERNAL,
        }
    }
}

/// Checks the outer-verified body of a `deploy_response` frame against
/// `store`. On success it appends the `Approved` log entry, and every call
/// runs inside [`Store::with_log_gate`]. The module doc gives the payload
/// shape and the reasons for both.
pub fn verify_deploy(store: &Store, payload: &Value) -> Result<VerifiedDeploy, VerifyError> {
    store.with_log_gate(|| {
        let result = verify_deploy_gated(store, payload);
        match &result {
            Ok(v) => {
                tracing::info!(request_id = %v.request_id, serial = v.serial, "verify_deploy: approved");
            }
            Err(err) => record_refusal(store, payload, err),
        }
        result
    })
}

/// The checks of [`verify_deploy`], which must be called with the log gate
/// held. Called without it, two concurrent calls can both approve one
/// request (module doc, "A request is marked used").
fn verify_deploy_gated(store: &Store, payload: &Value) -> Result<VerifiedDeploy, VerifyError> {
    let action = require_str(payload, "action")?;
    let request_id = require_hex(payload, "request_id", REQUEST_ID_HEX_LEN)?;
    let bundle_sha256 = require_hex(payload, "bundle_sha256", SHA256_HEX_LEN)?;
    let claimed_serial = require_u64(payload, "serial")?;
    let deploy_sig = require_str(payload, "deploy_sig")?;

    if action != DEPLOY_ACTION {
        return Err(VerifyError::WrongAction);
    }

    // Checked before the pending stage, so a logged approval is refused as
    // spent whether the pending slot has since been consumed, cleared or
    // replaced by a new stage.
    if already_approved(store, request_id)? {
        return Err(VerifyError::RequestSpent);
    }

    let meta = match store.pending() {
        Some(meta) if meta.request_id == request_id => meta,
        _ => return Err(VerifyError::NoSuchRequest),
    };

    // The hash and serial comparisons refuse a claim that differs from the
    // record, which the rebuilt signed message never reads.
    if !constant_time_eq(bundle_sha256.as_bytes(), meta.sha256.as_bytes()) {
        return Err(VerifyError::HashMismatch);
    }

    let current_serial = store
        .peek_next_serial()
        .map_err(|e| VerifyError::StoreError(e.to_string()))?;
    if claimed_serial != current_serial {
        return Err(VerifyError::SerialMismatch);
    }

    if proto::frame::now_ms() >= meta.expires_at {
        return Err(VerifyError::Expired);
    }

    let pinned = store.pinned_signers();
    if pinned.is_empty() {
        return Err(VerifyError::NoPinnedSigner);
    }

    let signature = decode_signature(deploy_sig)?;
    let message = deploy_inner_string(&meta.request_id, &meta.sha256, current_serial);
    if !any_signer_verifies(&pinned, &message, &signature) {
        return Err(VerifyError::BadSignature);
    }

    record_approval(store, &meta, current_serial, deploy_sig)?;

    Ok(VerifiedDeploy {
        request_id: meta.request_id,
        bundle_sha256: meta.sha256,
        serial: current_serial,
        targets: meta.targets,
    })
}

/// Logs a refusal that `verify_deploy` is about to return. `request_id` and
/// `bundle_sha256` are read from `payload` without [`require_hex`]'s
/// validation, so a payload refused before validation still gets an entry,
/// with an empty string for a field that is not a string.
fn record_refusal(store: &Store, payload: &Value, err: &VerifyError) {
    let request_id = payload
        .get("request_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let bundle_sha256 = payload
        .get("bundle_sha256")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    tracing::warn!(
        request_id = %request_id,
        reason = %err,
        "verify_deploy: refused a deploy_response"
    );
    if let Err(log_err) = store.append_log(LogEntry {
        ts: proto::frame::now_ms(),
        event: LogEvent::Refused,
        request_id,
        sha256: bundle_sha256,
        serial: None,
        sig: None,
        detail: Some(err.to_string()),
    }) {
        tracing::error!(
            error = %log_err,
            "verify_deploy: could not durably record a refusal"
        );
    }
}

/// `Installed` counts too because a caller that installs is not
/// required to log `Approved` again, and either entry means the request has
/// been verified once.
fn already_approved(store: &Store, request_id: &str) -> Result<bool, VerifyError> {
    let entries = store
        .log_entries()
        .map_err(|e| VerifyError::StoreError(e.to_string()))?;
    Ok(entries.iter().any(|entry| {
        entry.request_id == request_id
            && matches!(entry.event, LogEvent::Approved | LogEvent::Installed)
    }))
}

/// Appends the `Approved` entry [`already_approved`] reads, after every other
/// check has passed. A failed append is a [`VerifyError::StoreError`], because
/// without the entry the same approval would verify again.
fn record_approval(
    store: &Store,
    meta: &StagedMeta,
    serial: u64,
    deploy_sig: &str,
) -> Result<(), VerifyError> {
    store
        .append_log(LogEntry {
            ts: proto::frame::now_ms(),
            event: LogEvent::Approved,
            request_id: meta.request_id.clone(),
            sha256: meta.sha256.clone(),
            serial: Some(serial),
            sig: Some(deploy_sig.to_string()),
            detail: None,
        })
        .map_err(|e| VerifyError::StoreError(e.to_string()))
}

/// Kept apart from [`any_signer_verifies`] so an encoding fault is reported
/// as [`VerifyError::BadEncoding`], not as a signature that no key verifies
/// (module doc, "Strict verification").
pub(crate) fn decode_signature(sig_b64: &str) -> Result<Signature, VerifyError> {
    let bad_encoding = || VerifyError::BadEncoding {
        field: "deploy_sig",
    };
    let sig_bytes = B64.decode(sig_b64).map_err(|_| bad_encoding())?;
    let sig_bytes: [u8; 64] = sig_bytes.try_into().map_err(|_| bad_encoding())?;
    Ok(Signature::from_bytes(&sig_bytes))
}

/// Whether any pinned key verifies `signature` over `message` with
/// [`VerifyingKey::verify_strict`], never the non-strict
/// [`ed25519_dalek::Verifier::verify`] (module doc, "Strict verification").
/// A pinned key that does not decode (bad hex, wrong length, not a curve
/// point) is skipped, so one damaged `signers/*.pub` file does not disable the
/// other keys. `Store::pinned_signers` skips such files the same way.
/// `Store::promote_candidate` refuses a weak key when it is pinned, and the
/// strict check here also covers a `signers/*.pub` file written by other
/// means.
pub(crate) fn any_signer_verifies(
    pinned: &[SignerKey],
    message: &str,
    signature: &Signature,
) -> bool {
    for signer in pinned {
        let Some(pub_hex) = normalize_sign_pub(&signer.public_key) else {
            continue;
        };
        let Ok(pub_bytes) = hex::decode(&pub_hex) else {
            continue;
        };
        let Ok(pub_bytes): Result<[u8; 32], _> = pub_bytes.try_into() else {
            continue;
        };
        let Ok(key) = VerifyingKey::from_bytes(&pub_bytes) else {
            continue;
        };
        if key.verify_strict(message.as_bytes(), signature).is_ok() {
            return true;
        }
    }
    false
}

fn require_str<'a>(payload: &'a Value, field: &'static str) -> Result<&'a str, VerifyError> {
    payload
        .get(field)
        .and_then(Value::as_str)
        .ok_or(VerifyError::Malformed { field })
}

fn require_hex<'a>(
    payload: &'a Value,
    field: &'static str,
    len: usize,
) -> Result<&'a str, VerifyError> {
    let s = require_str(payload, field)?;
    if s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        Ok(s)
    } else {
        Err(VerifyError::WrongShape { field })
    }
}

fn require_u64(payload: &Value, field: &'static str) -> Result<u64, VerifyError> {
    payload
        .get(field)
        .and_then(Value::as_u64)
        .ok_or(VerifyError::Malformed { field })
}

/// Constant-time comparison of `bundle_sha256`, although the hash is not
/// secret (the card shows it). It is used so that no comparison in the
/// signature-verification path has to be proven timing-insensitive before it
/// is edited, and it costs nothing measurable on 64 bytes. The signature
/// check itself is not a byte comparison:
/// [`ed25519_dalek::VerifyingKey::verify_strict`] checks a curve equation, so
/// no constant-time comparison is needed around it.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::Signer as _;

    use super::*;

    /// A damaged pinned key ahead of a valid one must not stop the valid one
    /// from verifying. The damaged entry is 64 hex characters, so
    /// `normalize_sign_pub` and the hex decode pass, but it is `y = 2`, which
    /// no curve point has, so only `VerifyingKey::from_bytes` refuses it. It is
    /// listed first because a key after the valid one is never reached.
    /// Observed mutation: `return false` in place of the `continue` after
    /// `VerifyingKey::from_bytes` failed this test.
    #[test]
    fn a_damaged_pinned_key_ahead_of_a_valid_one_is_skipped() {
        let damaged_hex = format!("02{}", "00".repeat(31));
        let damaged_bytes: [u8; 32] = hex::decode(&damaged_hex).unwrap().try_into().unwrap();
        assert!(normalize_sign_pub(&damaged_hex).is_some());
        assert!(VerifyingKey::from_bytes(&damaged_bytes).is_err());

        let key = proto::identity::new_signing_key();
        let message = deploy_inner_string(&"11".repeat(16), &"22".repeat(32), 1);
        let signature = key.sign(message.as_bytes());
        let pinned = [
            SignerKey {
                fingerprint: "damaged".to_string(),
                public_key: damaged_hex,
            },
            SignerKey {
                fingerprint: "valid".to_string(),
                public_key: hex::encode(key.verifying_key().as_bytes()),
            },
        ];
        assert!(any_signer_verifies(&pinned, &message, &signature));
    }
}
