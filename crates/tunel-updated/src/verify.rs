//! Verifying a phone's tap against the updater's own state. If this boundary
//! is wrong, a resident can turn its own staged bytes into a root-approved
//! deploy.
//!
//! [`verify_deploy`] takes the forwarded, already-outer-verified payload of a
//! `deploy_response` frame and decides whether it is a genuine, current,
//! unspent approval of the bundle this process itself has sitting in
//! quarantine. It checks *only* against this process's own records —
//! [`crate::store::Store`], and nothing the payload claims is ever trusted on
//! its own word.
//!
//! ## The payload shape this module reads
//!
//! `proto::update::TunToUpdater::Response::payload` deliberately carries the
//! entire verified outer payload without narrowing it, because the updater is
//! the component that independently re-parses and verifies the *inner* layer.
//! This module accepts the shape documented by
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
//! `deploy_sig` is the ed25519 signature, base64-encoded the same way
//! [`proto::identity::signed_body`] encodes one, over
//! [`proto::update::deploy_inner_string`]'s output. `action`, `request_id`
//! and `bundle_sha256` are carried in the clear alongside it — as the module
//! doc on `deploy_inner_string` says, they exist in the payload only so the
//! phone can show the operator what it is about to sign; nothing here trusts
//! them as anything but a claim to be checked against this process's own
//! records, most of which (see below) is checked *before* the signature ever
//! runs. Pinned signer keys ([`crate::store::Store::pinned_signers`]) are
//! read as lowercase hex, the same convention
//! [`proto::identity::normalize_sign_pub`] enforces throughout this
//! workspace — this module calls that function directly rather than
//! reimplementing hex validation.
//!
//! ## The one invariant everything else here serves
//!
//! **[`proto::update::deploy_inner_string`] is reconstructed from this
//! process's own [`crate::store::StagedMeta`] and its own
//! [`crate::store::Store::peek_next_serial`], never from the three values as
//! the payload states them.** Reading them out of the payload and signing
//! bytes it invented from that would verify a signature over whatever the
//! device claimed — every test green, and the binding to what is actually
//! sitting in quarantine silently gone. See that function's own doc comment,
//! which states this as the whole point of the design.
//!
//! The explicit `bundle_sha256` and `serial` comparisons below
//! ([`VerifyError::HashMismatch`], [`VerifyError::SerialMismatch`]) are a
//! second, independent enforcement of the same invariant, not decoration on
//! top of it. Each answers a scenario the other does not:
//!
//! * A claim tampered *after* an honest signature was computed over the
//!   correct values (the payload's `deploy_sig` still verifies fine, because
//!   reconstruction never reads the tampered claim at all) is caught **only**
//!   by the explicit comparison — reconstruction-from-the-store has nothing
//!   to say about a field it never looks at.
//! * A stale-but-honest signature, replayed once the store's own record for
//!   that `request_id` has moved on (a re-stage under a freed id — `Store`'s
//!   module doc says this is allowed), is caught by *either*: the explicit
//!   comparison refuses it as a claim that disagrees with the current
//!   record, and reconstruction-from-the-store would independently refuse
//!   the same payload as a bad signature, because the old signature does not
//!   cover the new record's bytes. Once the explicit checks hold, the two are
//!   provably the same comparison for this specific payload — by the time
//!   reconstruction runs, `store.pending()`'s own match has already forced
//!   the claimed `request_id` to equal the record's, and `HashMismatch`/
//!   `SerialMismatch` have already forced `bundle_sha256`/`serial` to match
//!   too — so which of the two (equal) values reconstruction reads makes no
//!   observable difference for *this* call. It still reads the store's, on
//!   the principle that the record the store just checked its own guards
//!   against is the one authority that should also be the one thing a
//!   signature is ever checked against, rather than leaving that an
//!   accident of which guards happen to run first.
//!
//! Together they are what makes the disagreement between "what the operator
//! was shown and signed" and "what is about to be installed" impossible to
//! reach `Ok` through, from either direction. See `crates/tunel-updated/
//! tests/verify.rs` for the test that isolates each half.
//!
//! ## Why a request can be "spent" even though `Store` itself does not track that
//!
//! `crates/tunel-updated/src/store.rs`'s module doc states plainly that the
//! store's at-most-one-pending check does not make a `request_id` single-use
//! across its whole lifetime, and that nothing in `Store` remembers a
//! `request_id` was ever seen before. This module still has to answer "is
//! this request unused" — the brief's own words — so it answers it the way
//! `Store` was already built to be asked: [`crate::store::LogEvent::Approved`]
//! exists in `log.jsonl` for exactly this moment, and a successful
//! [`verify_deploy`] call is what writes one, in the same call that
//! verifies. A second call presenting the same (even genuinely, validly
//! signed) payload therefore finds that entry already on record and refuses
//! with [`VerifyError::RequestSpent`] — before it even reaches the pending
//! stage, so this holds whether or not anything has called
//! [`crate::store::Store::consume_pending`] yet. Nothing new was invented to
//! make this possible: `LogEvent::Approved` and `Store::append_log`/
//! `Store::log_entries` already existed for precisely this shape of question.
//!
//! **This makes `verify_deploy` a function with a side effect on success, not
//! a pure predicate**, and that shape invites exactly the race reproduced
//! here: two threads sharing one `Arc<Store>` (the ordinary
//! shape of a `Store` handed to every task on an async server), calling
//! `verify_deploy` with the same valid payload at the same instant, both got
//! back `Ok` — 20 rounds out of 20 — because nothing between the "already
//! approved?" read and the `Approved` write stopped a second caller from
//! reading the same stale "not yet" answer the first one did. Worse,
//! `Store::append_log`'s write used to be two separate `write_all` calls (the
//! JSON, then the newline); two concurrent appends could interleave into one
//! unparseable physical line, and since `Store::log_entries` silently skips
//! what it cannot parse, 3 of 40 rounds ended with the `Approved` marker
//! **erased outright** — a third, later, fully sequential call to
//! `verify_deploy` with the same payload then returned `Ok` again. **Every
//! call to `verify_deploy` now runs inside [`Store::with_log_gate`]**, held
//! for the function's *entire* body, not narrowed to just the check and the
//! write — the work in between (looking up the pending stage, checking the
//! signature) has to see the same, unchanging view of "has this been
//! approved yet" that the eventual write commits, or the gate protects
//! nothing. `Store::append_log` also now writes the line and its trailing
//! newline in one `write_all` call, closing the interleaving hole
//! independently of the gate — see that method's own doc comment. Neither fix
//! alone was sufficient: the single-writer fix does not stop two writers, and
//! the gate does not stop one writer's non-atomic write from being observed
//! mid-write by anything reading the file directly (nothing here does that,
//! but the fix is cheap and removes the assumption).
//!
//! ## Every refusal is written to `log.jsonl` too
//!
//! An operator being probed with forged `deploy_response`s used to have no
//! record of it at all — only a successful verification wrote anything
//! durable. Every exit from [`verify_deploy`] now goes through one place
//! ([`record_refusal`]) on the way out if it is an `Err`, which appends a
//! [`crate::store::LogEvent::Refused`] line carrying whatever `request_id`
//! and `bundle_sha256` the payload *claimed* (read best-effort, without the
//! validation the rest of this module applies — a malformed payload that
//! never even had a well-formed `request_id` still gets a line, with an
//! empty string in its place, rather than no line at all) and a `detail`
//! string that is the refusal's own `Display` text. It also emits a
//! `tracing::warn!`. Both are best-effort: a failure to append the log line
//! itself does not change what `verify_deploy` returns — the *original*
//! refusal is still the right answer, and a logging failure must not be
//! reported as if it were a different, more interesting refusal reason.
//! Logging runs inside the same [`Store::with_log_gate`] section as
//! everything else in the call, which is incidental (nothing about writing a
//! `Refused` line needs the gate's mutual exclusion) rather than load-bearing.
//!
//! ## Time: wall clock is a backstop here, never the gate
//!
//! `StagedMeta::expires_at` is wall clock, and `stage.rs`'s own module doc
//! explains why this process must not keep re-deciding "has this expired?"
//! against wall clock for fifteen minutes at a time (an NTP step in either
//! direction). The actual gate is `stage.rs`'s `sweep_due`, which tracks a
//! monotonic [`std::time::Instant`] once a stage is known and clears
//! `Store`'s pending slot through it — by the time an expired stage's
//! `request_id` would reach this function, `Store::pending` has usually
//! already stopped returning it, for a monotonic reason this module never
//! has to reconstruct on its own.
//!
//! This function has no monotonic clock of its own to compare against —
//! `verify_deploy`'s signature is `(&Store, &Value)`, and a monotonic
//! deadline lives only in `stage.rs`'s in-process `Shared` state, which nothing
//! here has a handle to. [`VerifyError::Expired`] is therefore a **wall-clock
//! backstop for the narrow race window** between a stage genuinely expiring
//! and the next sweep tick catching up (production sweeps every 30 seconds;
//! see `stage.rs::SWEEP_INTERVAL`) — not a resurrection of wall clock as the
//! primary gate. A backward NTP step could in principle make this backstop
//! under-fire (accept slightly past the monotonic deadline) or a forward step
//! over-fire (refuse slightly early); neither reaches further than that
//! narrow a window, and the monotonic sweep remains the authority for
//! everything outside it.
//!
//! ## Strict verification, and why `BadEncoding` is not `BadSignature`
//!
//! Signature verification uses [`ed25519_dalek::VerifyingKey::verify_strict`],
//! never the non-strict [`ed25519_dalek::Verifier::verify`]. Pinning the
//! ed25519 identity point (`01` followed by 31 zero bytes —
//! see `crates/tunel-updated/src/store.rs::reject_weak_signer_key` for the
//! second, independent refusal added at the point such a key would be
//! pinned) as a signer and then presented a fixed 64-byte constant as
//! `deploy_sig`: under the non-strict check it verified against *any*
//! message, for *any* pinned identity-adjacent key, with no signature ever
//! actually computed. `verify_strict` performs the two additional
//! malleability checks non-strict verification skips (rejecting a small-order
//! `R` or public key), which closes this. [`VerifyError::BadEncoding`] is a
//! separate variant from [`VerifyError::BadSignature`] for the reason every
//! other pair of variants here is separate: `deploy_sig` that is not valid
//! base64, or not 64 bytes once decoded, is a syntax problem the operator's
//! phone has, not a cryptographic failure — collapsing the two would send a
//! later debugging session at the signature instead of at the encoding.

use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::Value;

use proto::identity::normalize_sign_pub;
use proto::update::{deploy_inner_string, DeployTarget};

use crate::store::{LogEntry, LogEvent, SignerKey, StagedMeta, Store};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// The action word a `deploy_response`'s inner payload must carry. Distinct
/// from [`proto::update::DEPLOY_INNER_ACTION`] — that constant is what goes
/// *inside* the signed bytes; this is the plain-text `action` field carried
/// alongside them in the payload this module parses, matching the design
/// proposal's example payload verbatim.
const DEPLOY_ACTION: &str = "deploy";

/// A `request_id`, hex-encoded from `stage::mint_request_id`'s 128 bits (see
/// `crates/tunel-updated/src/stage.rs`), is exactly this many characters.
const REQUEST_ID_HEX_LEN: usize = 32;

/// A SHA-256 digest, hex-encoded, is exactly this many characters — the same
/// width [`proto::update::DeployCard`]'s own `bundle_sha256` check uses.
const SHA256_HEX_LEN: usize = 64;

/// What a successfully verified `deploy_response` established, built
/// entirely from this process's own [`StagedMeta`] and its own
/// [`Store::peek_next_serial`] — never from the payload. The card handler uses
/// it to mint the same serial, consume the pending bundle, and build the
/// install plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDeploy {
    /// The pending stage's own `request_id`, from the store's record.
    pub request_id: String,
    /// The quarantined bundle's own hash, from the store's record.
    pub bundle_sha256: String,
    /// The serial this install will become, from
    /// [`Store::peek_next_serial`] at the moment of verification — a *peek*,
    /// not a mint. This type alone cannot guarantee that a later
    /// [`Store::next_serial`] returns the same value. The card handler closes
    /// that gap by holding its process-wide install gate across verify and
    /// mint, remaining the only `next_serial` caller, and refusing a mismatch
    /// before consuming or installing anything.
    pub serial: u64,
    /// What the bundle replaces, from the store's record — carried through
    /// so a caller building an install plan does not have to re-open and
    /// re-parse the bundle to learn what [`crate::bundle::validate_bundle`]
    /// already determined when it was staged.
    pub targets: Vec<DeployTarget>,
}

/// Why a `deploy_response` was refused, or could not be read at all. Every
/// variant is a distinct reason with a distinct meaning for the operator —
/// see this module's doc comment for why several of these could not simply
/// collapse into one boolean.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum VerifyError {
    /// The payload is not a JSON object, or a required field is missing or
    /// the wrong JSON type. Carries which field, for a log line — never sent
    /// anywhere else, the same posture `proto::action::ActionError` takes on
    /// a field name for the same reason (a surplus or malformed field's name
    /// can be the sender's own bytes).
    #[error("payload field {field:?} is missing or the wrong type")]
    Malformed { field: &'static str },
    /// `request_id` or `bundle_sha256` is present and a string, but is not
    /// the exact hex shape this module ever mints or hashes into. Distinct
    /// from [`Self::Malformed`] because the field *is* the right JSON type;
    /// its content is what is wrong.
    #[error("payload field {field:?} is not the expected hex shape")]
    WrongShape { field: &'static str },
    /// `action` is present and a string but is not `"deploy"`.
    #[error("payload action is not {DEPLOY_ACTION:?}")]
    WrongAction,
    /// No pinned signer key exists at all. Per `Store::pinned_signers`'s own
    /// doc comment, an empty list must never be read as "not yet
    /// provisioned, trust whichever key answers first" — this variant is the
    /// refusal that keeps that reading from ever happening here.
    #[error("No signer key is pinned. Nothing can verify a deploy approval.")]
    NoPinnedSigner,
    /// `request_id` names neither the currently pending stage nor any
    /// request this process has ever recorded as approved. Unknown, not
    /// merely unmatched — see [`Self::RequestSpent`] for the case this is
    /// deliberately kept apart from.
    #[error("request_id does not name a pending or previously approved stage")]
    NoSuchRequest,
    /// `request_id` names a request already recorded in `log.jsonl` as
    /// approved (or installed). A signed approval is one-shot; this is what
    /// makes replaying a captured or previously-used `deploy_response` fail,
    /// whether or not the pending slot itself has been consumed yet.
    #[error("This request was already approved once. An approval is single-use.")]
    RequestSpent,
    /// The claimed `bundle_sha256` does not equal the quarantined bundle's
    /// own hash, as this process itself computed it while staging. See the
    /// module doc's account of why this is checked explicitly rather than
    /// left to the signature alone.
    #[error("payload's claimed bundle_sha256 does not match the quarantined bundle")]
    HashMismatch,
    /// The claimed `serial` does not equal what
    /// [`Store::peek_next_serial`] reports this install would become right
    /// now. Same reasoning as [`Self::HashMismatch`].
    #[error("payload's claimed serial does not match the store's current serial")]
    SerialMismatch,
    /// The pending stage's `expires_at` is at or before now. A wall-clock
    /// backstop, not the primary gate — see the module doc's closing
    /// section.
    #[error("the stage's approval window has closed")]
    Expired,
    /// `deploy_sig` is not valid base64, or does not decode to exactly 64
    /// bytes. A syntax fault on the phone's own encoding, distinct from
    /// [`Self::BadSignature`] — see the module doc's "Strict verification"
    /// section for why collapsing the two would mislead whoever debugs a
    /// refusal later.
    #[error("payload field {field:?} did not decode as a 64-byte signature")]
    BadEncoding { field: &'static str },
    /// `deploy_sig` decoded correctly but did not verify against
    /// [`proto::update::deploy_inner_string`] reconstructed from this
    /// process's own record, under any pinned signer key, using
    /// [`ed25519_dalek::VerifyingKey::verify_strict`].
    #[error("the inner signature does not verify against any pinned signer key")]
    BadSignature,
    /// A `Store` read or write this function needed failed for a reason
    /// unrelated to the approval's own validity (an I/O error reading
    /// `log.jsonl`, a corrupt `serial` counter file, and the like). Distinct
    /// from every variant above: those are refusals about the *approval*,
    /// this is a refusal because this process could not finish checking one
    /// — including, on the success path, that the one-shot `Approved` marker
    /// itself could not be written durably, which must not be reported as a
    /// successful verification.
    ///
    /// **The wrapped text is an `anyhow` error's `Display` output and can
    /// contain this process's own filesystem paths (the store's root, in
    /// particular).** Every other variant here carries only `&'static str`
    /// data for exactly this reason — this is the one exception, and it must
    /// never be forwarded to a device. `crate::card::run_response` is the
    /// live call site that reaches [`verify_deploy`] from a real
    /// `card.sock` connection, and its own `safe_refusal_message` helper is
    /// what enforces this: every other `VerifyError` variant's text is
    /// forwarded to the phone verbatim, and this one alone is replaced with
    /// a generic message, logged in full only on this process's own side.
    #[error("the store could not be read or written: {0}")]
    StoreError(String),
}

/// Checks `payload` — the forwarded, already outer-verified body of a
/// `deploy_response` frame — against `store`'s own state, in `store`'s own
/// process. See the module doc for the payload shape expected, the
/// reconstruct-never-trust invariant this function exists to uphold, why a
/// successful call is not side-effect-free, and why every call — successful
/// or not — runs inside [`Store::with_log_gate`].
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

/// The whole of [`verify_deploy`]'s decision, run with the log gate already
/// held by its one caller. Never call this directly instead of
/// [`verify_deploy`] — doing so would run the checks without the mutual
/// exclusion the module doc's race-condition section explains is load
/// bearing, not optional.
fn verify_deploy_gated(store: &Store, payload: &Value) -> Result<VerifiedDeploy, VerifyError> {
    let action = require_str(payload, "action")?;
    let request_id = require_hex(payload, "request_id", REQUEST_ID_HEX_LEN)?;
    let bundle_sha256 = require_hex(payload, "bundle_sha256", SHA256_HEX_LEN)?;
    let claimed_serial = require_u64(payload, "serial")?;
    let deploy_sig = require_str(payload, "deploy_sig")?;

    if action != DEPLOY_ACTION {
        return Err(VerifyError::WrongAction);
    }

    // Checked before anything else about the pending stage: a request this
    // process already logged as approved is refused as spent regardless of
    // whether the pending slot has since been consumed, cleared, or
    // superseded by a fresh stage. See the module doc's "why a request can
    // be spent" section.
    if already_approved(store, request_id)? {
        return Err(VerifyError::RequestSpent);
    }

    let meta = match store.pending() {
        Some(meta) if meta.request_id == request_id => meta,
        _ => return Err(VerifyError::NoSuchRequest),
    };

    // From here on, every comparison is against `meta` — this process's own
    // record — never against the payload's claims. The two explicit
    // comparisons below exist for the reason the module doc gives: catching
    // a claim that disagrees with the record by name, even though
    // reconstruction (further down) never reads the claim at all.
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

/// Appends a [`LogEvent::Refused`] line and emits a `tracing::warn!` for a
/// refusal `verify_deploy` is about to return — see the module doc's "every
/// refusal is written to `log.jsonl` too" section. `request_id` and
/// `bundle_sha256` are read best-effort straight off `payload`, without the
/// validation [`require_hex`] applies: a payload malformed enough to be
/// refused before either field was ever validated still gets a line, with an
/// empty string standing in for whichever field was not a usable string —
/// never this function's problem to fail over. Best-effort throughout: if
/// `store.append_log` itself fails, that is reported with its own
/// `tracing::error!` rather than changing what `verify_deploy` returns —
/// `err` is already the right answer, and a logging failure must not read as
/// a different, more interesting refusal reason.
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

/// Whether `log.jsonl` already carries an `Approved` or `Installed` entry
/// for `request_id` — the durable "used" marker this module reads and
/// writes, since [`Store`] itself deliberately does not track that (see the
/// module doc). `Installed` is included alongside `Approved` because a
/// caller of [`verify_deploy`] that goes on to install is not required to
/// also re-log `Approved` a second time; either event means this request has
/// already gone through verification once.
fn already_approved(store: &Store, request_id: &str) -> Result<bool, VerifyError> {
    let entries = store
        .log_entries()
        .map_err(|e| VerifyError::StoreError(e.to_string()))?;
    Ok(entries.iter().any(|entry| {
        entry.request_id == request_id
            && matches!(entry.event, LogEvent::Approved | LogEvent::Installed)
    }))
}

/// Writes the one-shot `Approved` marker [`already_approved`] checks for.
/// Called only once every other check in [`verify_deploy`] has passed —
/// a failure here is reported as [`VerifyError::StoreError`] rather than a
/// successful verification, because a marker that did not durably land would
/// leave the request re-verifiable.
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

/// Decodes `sig_b64` as base64 into exactly 64 bytes, or
/// [`VerifyError::BadEncoding`] naming the field. Kept separate from
/// [`any_signer_verifies`] so a syntax fault in the encoding — not valid
/// base64, or the wrong decoded length — is reported distinctly from every
/// pinned key failing to verify a well-formed signature; see the module
/// doc's "Strict verification" section.
pub(crate) fn decode_signature(sig_b64: &str) -> Result<Signature, VerifyError> {
    let bad_encoding = || VerifyError::BadEncoding {
        field: "deploy_sig",
    };
    let sig_bytes = B64.decode(sig_b64).map_err(|_| bad_encoding())?;
    let sig_bytes: [u8; 64] = sig_bytes.try_into().map_err(|_| bad_encoding())?;
    Ok(Signature::from_bytes(&sig_bytes))
}

/// Whether any pinned key verifies `signature` over `message`, using
/// [`VerifyingKey::verify_strict`] — never the non-strict [`ed25519_dalek::
/// Verifier::verify`]; see the module doc's "Strict verification" section for
/// the exploit that distinction closes. A pinned key this process cannot
/// itself decode (bad hex, wrong length, not a valid curve point at all) is
/// skipped rather than treated as a hard error — a single damaged
/// `signers/*.pub` file must not be able to make every other pinned key
/// unusable, matching `Store::pinned_signers`'s own best-effort posture for
/// the same file. `Store::promote_candidate` refuses a weak key at the point
/// it would be pinned (see that method's own doc comment), so this is
/// defense in depth against a `signers/*.pub` file placed some other way, not
/// the only thing standing between a weak key and a forged approval.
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

/// A required string field, or [`VerifyError::Malformed`] naming it.
fn require_str<'a>(payload: &'a Value, field: &'static str) -> Result<&'a str, VerifyError> {
    payload
        .get(field)
        .and_then(Value::as_str)
        .ok_or(VerifyError::Malformed { field })
}

/// A required field that must be a string of exactly `len` lowercase hex
/// characters, or a distinct error naming which failure applied: present but
/// the wrong JSON type is [`VerifyError::Malformed`]; present, a string, and
/// the wrong shape is [`VerifyError::WrongShape`].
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

/// A required `u64` field, or [`VerifyError::Malformed`] naming it. `serial`
/// is the only field of this type this module reads.
fn require_u64(payload: &Value, field: &'static str) -> Result<u64, VerifyError> {
    payload
        .get(field)
        .and_then(Value::as_u64)
        .ok_or(VerifyError::Malformed { field })
}

/// A constant-time byte comparison for `bundle_sha256`, even though the
/// value it compares is not a secret — see this module's own doc comment on
/// [`VerifyError::HashMismatch`] and the rule that a `request_id` is not a
/// secret, which applies here too: the hash is displayed on the
/// card in the clear. Used anyway because the comparison sits directly next
/// to a signature-verification path in the same function, where a future
/// edit reasoning about "which comparisons here are
/// timing-sensitive" benefits from not having to first prove this one is
/// exempt; it costs nothing measurable at 32 bytes. The actual
/// timing-sensitive check — whether `deploy_sig` verifies — is never done as
/// a raw byte comparison at all: [`ed25519_dalek::VerifyingKey::verify`]
/// checks a curve equation, not equality against a stored secret, so no
/// comparison of this shape is needed or added around it.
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
