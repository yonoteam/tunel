//! Integration tests for [`verify_deploy`] — the one function this whole
//! round exists to get right (see `crates/tunel-updated/src/verify.rs`'s own
//! module doc). Every test here drives a real [`Store`] on a real temp
//! directory, the same shape `tests/store.rs` and `tests/stage.rs` use, and
//! builds payloads the way a phone would: sign a canonical inner string with
//! a real ed25519 keypair, wrap it in a `serde_json::Value` object, hand that
//! straight to `verify_deploy`.
//!
//! Each test's doc comment states the property it holds and the mutation
//! that would break it, per this round's standing testing requirement. A
//! representative set of these mutations were actually performed against
//! `src/verify.rs`, run, observed failing, and reverted; each such test says
//! so explicitly. The rest state the mutation and the expected observation
//! without a recorded run — see the task report for the full account of
//! which is which.

use std::path::Path;
use std::sync::{Arc, Barrier};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::json;

use proto::update::{deploy_inner_string, DeployResponseInner, DeployTarget};
use tunel_updated::store::{LogEvent, StagedMeta, Store};
use tunel_updated::verify::{verify_deploy, VerifyError};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

// -------------------------------------------------------------- fixtures

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// A fresh, open `Store` on its own temp directory.
fn temp_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    (dir, store)
}

/// Pins `verifying_key` (hex-encoded) as a trusted signer, going through the
/// same `trust_candidate` -> `promote_candidate` path the desk ceremony
/// uses, rather than writing into `signers/` directly — this is the real
/// public surface a pinned key ever arrives through.
fn pin_signer(store: &Store, verifying_key_hex: &str) {
    let fingerprint = store.trust_candidate(verifying_key_hex).unwrap();
    store.promote_candidate(&fingerprint).unwrap();
}

fn write_temp_bundle(dir: &std::path::Path, contents: &[u8]) -> std::path::PathBuf {
    let path = dir.join("incoming.bundle");
    std::fs::write(&path, contents).unwrap();
    path
}

/// Stages a bundle under a fresh `request_id`, returning the `StagedMeta`
/// `Store::pending()` will now report. `sha256` is whatever the caller
/// wants the store to believe was quarantined — these tests never run the
/// real `bundle::validate_bundle`, since what is under test is verification
/// against whatever `Store` already holds, not staging itself (`tests/
/// stage.rs` and `tests/bundle.rs` already cover that).
fn stage(store: &Store, request_id: &str, sha256: &str, expires_at: u64) -> StagedMeta {
    let scratch = tempfile::tempdir().unwrap();
    let bundle_path = write_temp_bundle(scratch.path(), b"pretend-bundle-bytes");
    let meta = StagedMeta {
        request_id: request_id.to_string(),
        sha256: sha256.to_string(),
        targets: vec![DeployTarget {
            name: "bin/tunneld".to_string(),
            bytes: 42,
        }],
        staged_at: now_ms(),
        expires_at,
        provenance: "test harness".to_string(),
        claimed_commit: None,
        claimed_summary: None,
    };
    store.record_stage(meta.clone(), &bundle_path).unwrap();
    meta
}

fn hex_id(byte: u8, len: usize) -> String {
    hex::encode(vec![byte; len / 2])
}

/// A JSON payload signed correctly over `meta`'s own fields at `serial`,
/// with `signing_key` — what an honest, current, correctly-signed
/// `deploy_response` looks like.
fn valid_payload(meta: &StagedMeta, serial: u64, signing_key: &SigningKey) -> serde_json::Value {
    signed_payload(
        &meta.request_id,
        &meta.sha256,
        serial,
        &meta.request_id,
        &meta.sha256,
        serial,
        signing_key,
    )
}

/// Builds a payload with independently controllable **claimed** fields
/// (what travels in the JSON) and **signed** fields (what the inner
/// signature actually covers) — the two are almost always the same, but
/// several tests below deliberately pull them apart to probe the
/// reconstruct-from-the-store invariant rather than the payload's own
/// internal consistency.
#[allow(clippy::too_many_arguments)]
fn signed_payload(
    claimed_request_id: &str,
    claimed_sha256: &str,
    claimed_serial: u64,
    signed_request_id: &str,
    signed_sha256: &str,
    signed_serial: u64,
    signing_key: &SigningKey,
) -> serde_json::Value {
    let message = deploy_inner_string(signed_request_id, signed_sha256, signed_serial);
    let sig = signing_key.sign(message.as_bytes());
    json!({
        "action": "deploy",
        "request_id": claimed_request_id,
        "bundle_sha256": claimed_sha256,
        "serial": claimed_serial,
        "deploy_sig": B64.encode(sig.to_bytes()),
    })
}

fn far_future() -> u64 {
    now_ms() + 15 * 60 * 1000
}

// -------------------------------------------------------- required tests
// (named directly by the task brief and the plan's own failing-state text)

#[test]
fn a_correctly_signed_current_payload_verifies() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0xab, 64);
    let meta = stage(&store, &hex_id(0x11, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let payload = valid_payload(&meta, serial, &key);

    let result = verify_deploy(&store, &payload).expect("a correctly signed current payload");
    assert_eq!(result.request_id, meta.request_id);
    assert_eq!(result.bundle_sha256, sha256);
    assert_eq!(result.serial, serial);
    assert_eq!(result.targets, meta.targets);
}

/// Property: a payload whose *claimed* `bundle_sha256` differs from the
/// store's own record is refused as `HashMismatch`, even when the payload's
/// signature is a perfectly valid signature — over the *original, correct*
/// values, not the tampered claim (a signature over the tampered claim would
/// fail as `BadSignature` instead, which is a different property; see
/// `a_stale_signature_over_a_superseded_bundle_is_refused` below).
/// This is the exact test the task brief names.
///
/// Mutation (performed and reverted): in
/// `verify_deploy`, delete the `if !constant_time_eq(bundle_sha256.as_bytes(),
/// meta.sha256.as_bytes())` block. Run: this test's tampered-hash payload
/// verified `Ok` instead of failing, because reconstruction never reads the
/// payload's claim in the first place — the explicit comparison was the only
/// thing catching it. Reverted after confirming the failure.
#[test]
fn a_payload_whose_claimed_hash_is_one_byte_off_is_refused() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0xab, 64);
    let meta = stage(&store, &hex_id(0x22, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();

    // Sign the correct, original values, then tamper with the claimed
    // bundle_sha256 field alone after the fact — one hex character changed,
    // one byte off.
    let mut tampered_sha256 = sha256.clone();
    tampered_sha256.replace_range(
        0..1,
        if &tampered_sha256[0..1] == "a" {
            "b"
        } else {
            "a"
        },
    );
    let payload = signed_payload(
        &meta.request_id,
        &tampered_sha256,
        serial,
        &meta.request_id,
        &sha256,
        serial,
        &key,
    );

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::HashMismatch)
    );

    // The otherwise-identical correct payload verifies fine — the brief's
    // own "while an otherwise-identical correct payload is `Ok`" half.
    let correct = valid_payload(&meta, serial, &key);
    assert!(verify_deploy(&store, &correct).is_ok());
}

/// Property: a valid, correctly-verified payload cannot be presented a
/// second time and verify again — an approval is one-shot. This is the
/// brief's own second named test.
///
/// Mutation (performed and reverted): in
/// `already_approved`, change `LogEvent::Approved | LogEvent::Installed` to
/// an arm that never matches (e.g. a pattern requiring `LogEvent::RolledBack`
/// instead). Run: the second `verify_deploy` call in this test succeeded
/// `Ok` instead of returning `RequestSpent`. Reverted after confirming the
/// failure.
#[test]
fn a_payload_replayed_after_the_first_successful_verification_is_spent() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0xcd, 64);
    let meta = stage(&store, &hex_id(0x33, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let payload = valid_payload(&meta, serial, &key);

    assert!(
        verify_deploy(&store, &payload).is_ok(),
        "first use must succeed"
    );
    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::RequestSpent),
        "the identical payload, replayed, must be refused as already spent"
    );
}

/// The same property as above, but exercised the way a real install would
/// actually leave things: the pending stage genuinely consumed
/// (`Store::consume_pending`) between the two `verify_deploy` calls, so the
/// second call finds nothing pending at all — not merely a still-pending
/// slot. `RequestSpent`, not `NoSuchRequest`, is what must come back: the
/// one-shot marker `verify_deploy` itself wrote on the first call is what a
/// caller depends on, independent of whether anything downstream ever
/// called `consume_pending`.
#[test]
fn a_payload_replayed_after_the_stage_was_consumed_is_still_spent() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0xef, 64);
    let meta = stage(&store, &hex_id(0x44, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let payload = valid_payload(&meta, serial, &key);

    let verified = verify_deploy(&store, &payload).expect("first use must succeed");
    store.consume_pending(verified.serial).unwrap();

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::RequestSpent),
        "spent status must survive the pending slot itself being freed"
    );
}

// ---------------------------------------------------- further adversarial cases

/// Property: a genuinely valid signature — signed honestly, by a pinned key,
/// over a bundle that really was staged under this `request_id` at the time
/// — must stop verifying the instant the store's *own* record for that
/// `request_id` changes underneath it. `Store`'s own module doc says a
/// caller may re-stage under a `request_id` that was already freed (nothing
/// in `Store` remembers a `request_id`'s history once its slot is clear), so
/// this is not a hypothetical: an old, honestly-signed approval for bundle H1
/// must not be honoured against different bytes H2 now sitting in quarantine
/// under the same id, even though H1's signature is completely real and was
/// never forged.
///
/// This is refused by the explicit `HashMismatch` comparison, not by
/// `BadSignature` — worth stating plainly, because it pins down a structural
/// fact about this module rather than an incidental one: by the point
/// `verify_deploy` ever calls `deploy_inner_string` to check a signature, the
/// claimed `request_id` (by the `store.pending()` match itself),
/// `bundle_sha256` (by the `HashMismatch` guard) and `serial` (by the
/// `SerialMismatch` guard) have *already* been forced equal to the store's
/// own record — so for this specific call, "reconstruct from the store" and
/// "reconstruct from the payload's claim" are mathematically the same
/// bytes, and a mutation that swapped one for the other would be invisible
/// to a test built this way. The mutation that actually matters — dropping
/// one of those three guards, so a claim and the store's record are allowed
/// to disagree at all — is what `a_payload_whose_claimed_hash_is_one_byte_off
/// _is_refused` (drop `HashMismatch`) and `a_claimed_serial_that_does_not
/// _match_the_store_is_refused` (drop `SerialMismatch`) each exercise and
/// were confirmed against directly. This test exists for the realistic
/// end-to-end scenario (a re-stage under a reused id, not a synthetically
/// tampered field) rather than as an additional discriminator for a
/// mutation the other two already catch.
#[test]
fn a_stale_signature_over_a_superseded_bundle_is_refused() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let request_id = hex_id(0x55, 32);
    let original_sha256 = hex_id(0x01, 64);
    let meta = stage(&store, &request_id, &original_sha256, far_future());
    let serial = store.peek_next_serial().unwrap();

    // The operator's own, honestly signed approval of the *original* bundle
    // -- internally consistent, nothing tampered.
    let payload = valid_payload(&meta, serial, &key);

    // The pending stage under the *same* request_id is now cleared and
    // replaced with different bytes. `Store::record_stage`'s own doc comment
    // says re-staging under a freed id is accepted; nothing in `Store`
    // forbids it, which is exactly why `verify_deploy` cannot rely on
    // `Store` alone to keep this from mattering.
    store.clear_pending().unwrap();
    let superseded_sha256 = hex_id(0x02, 64);
    stage(&store, &request_id, &superseded_sha256, far_future());

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::HashMismatch),
        "a genuinely valid signature over a bundle no longer in quarantine must not verify \
         against different bytes now staged under the same request_id"
    );
}

/// Property: a signature is cryptographically bound to the exact
/// `request_id` it was computed over — presenting it against a *different*
/// pending stage (even one the claimed `request_id` field correctly names)
/// does not verify. A simpler forgery-prevention check than the "reconstruct
/// from the store, not the payload" invariant the test above exercises: this
/// one holds even reasoning only about what the signature covers, without
/// needing the store's record to have changed underneath anything, because
/// `store.pending()`'s own match already requires `meta.request_id ==
/// request_id` before `meta.request_id` is ever used for reconstruction — so
/// at the point of signing, the two cannot differ; the only way to reach
/// this case is a signature computed over a request_id other than the one it
/// is now being presented against.
///
/// Mutation: none specific to this test beyond what the reconstruct-from-
/// store invariant already covers structurally (`meta.request_id` is the
/// only value that can reach `deploy_inner_string` here, and it is only ever
/// read after already being matched against the claim) — this test pins
/// that structural guarantee down as an explicit case rather than leaving it
/// implicit.
#[test]
fn a_signature_computed_over_a_different_request_id_is_refused() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x03, 64);
    let meta = stage(&store, &hex_id(0x66, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let unrelated_request_id = hex_id(0x99, 32);

    let payload = signed_payload(
        &meta.request_id,
        &sha256,
        serial,
        &unrelated_request_id,
        &sha256,
        serial,
        &key,
    );

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::BadSignature)
    );
}

/// Property: a valid signature from a key that was never pinned does not
/// verify, however well-formed. Distinguishes "wrong signer" from "no signer
/// at all" (`NoPinnedSigner`, tested separately below).
///
/// Mutation (performed and reverted): in
/// `any_signer_verifies`, change `if key.verify(...).is_ok() { return true;
/// }` to unconditionally `return true` on the first pinned key regardless of
/// the verify result. Run: this test's unpinned-key signature verified `Ok`
/// against the pinned key, without the signature ever actually being
/// checked. Reverted after confirming the failure.
#[test]
fn a_valid_signature_from_an_unpinned_key_is_refused() {
    let (_dir, store) = temp_store();
    let pinned_key = SigningKey::generate(&mut rand::rngs::OsRng);
    let unpinned_key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(pinned_key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x04, 64);
    let meta = stage(&store, &hex_id(0x77, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    // Signed correctly and consistently -- just with a key nobody pinned.
    let payload = valid_payload(&meta, serial, &unpinned_key);

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::BadSignature)
    );
}

/// Property: with no signer pinned at all, verification refuses outright —
/// `Store::pinned_signers`'s own doc comment states an empty list must never
/// be read as "nothing provisioned yet, trust whichever key answers first."
/// This test pins nothing.
///
/// Mutation (performed and reverted; a review caught this comment
/// having claimed the opposite of what the mutation actually does, and this
/// text reflects the corrected, re-run result): in `verify_deploy`, delete
/// the `if pinned.is_empty() { return Err(VerifyError::NoPinnedSigner); }`
/// guard. Run: `cargo test -p tunel-updated --test verify
/// no_pinned_signer_at_all_is_refused_distinctly`. Observed: `verify_deploy`
/// fell through to `any_signer_verifies` with an empty pinned slice, whose
/// `for` loop never runs, so it still returned `false` and the function
/// still returned `Err` overall — but the *variant* changed, from
/// `NoPinnedSigner` to `BadSignature`, and this test's `assert_eq!` compares
/// the exact variant, not merely "is it an `Err`". The assertion failed with
/// `left: Err(BadSignature), right: Err(NoPinnedSigner)`. Reverted after
/// confirming the failure. (An earlier version of this comment claimed the
/// mutation was invisible to this test — that was wrong: it reasoned about
/// whether *some* refusal still happened rather than about what
/// `assert_eq!` actually compares.)
#[test]
fn no_pinned_signer_at_all_is_refused_distinctly() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);

    let sha256 = hex_id(0x05, 64);
    let meta = stage(&store, &hex_id(0x88, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let payload = valid_payload(&meta, serial, &key);

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::NoPinnedSigner)
    );
}

/// Property: `request_id` naming neither the pending stage nor any logged
/// approval is refused as unknown.
///
/// Mutation: in `verify_deploy`, change the `_ => return
/// Err(VerifyError::NoSuchRequest)` arm of the `match store.pending()` to
/// instead fall through and use whatever `store.pending()` returned
/// regardless of a request_id match. Expected observation: this test's
/// unrelated `request_id` would verify against whatever bundle happens to be
/// pending, `Ok`, using a signature that was never computed for it.
#[test]
fn an_unknown_request_id_is_refused() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x06, 64);
    let meta = stage(&store, &hex_id(0xaa, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let unrelated_request_id = hex_id(0xbb, 32);

    // A fully self-consistent, correctly signed payload -- just for a
    // request_id nothing has ever staged.
    let payload = signed_payload(
        &unrelated_request_id,
        &sha256,
        serial,
        &unrelated_request_id,
        &sha256,
        serial,
        &key,
    );
    let _ = meta; // establishes a *different* pending stage exists at all

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::NoSuchRequest)
    );
}

/// Property: a claimed `serial` that does not match
/// `Store::peek_next_serial`'s current answer is refused distinctly, the
/// same "claim disagrees with the record" shape as `HashMismatch`.
///
/// Mutation (performed and reverted): in
/// `verify_deploy`, delete the `if claimed_serial != current_serial` block.
/// Run: this test's payload — which claims a serial one higher than the
/// store's real next serial while still signing correctly over the store's
/// *real* serial, so the signature itself remains valid — verified `Ok`
/// instead of failing, since reconstruction never reads the claimed serial
/// and nothing else caught the disagreement. Reverted after confirming the
/// failure.
#[test]
fn a_claimed_serial_that_does_not_match_the_store_is_refused() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x07, 64);
    let meta = stage(&store, &hex_id(0xcc, 32), &sha256, far_future());
    let real_serial = store.peek_next_serial().unwrap();

    // Signed correctly over the store's real serial, but the claimed
    // field in the payload says one higher.
    let payload = signed_payload(
        &meta.request_id,
        &sha256,
        real_serial + 1,
        &meta.request_id,
        &sha256,
        real_serial,
        &key,
    );

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::SerialMismatch)
    );
}

/// Property: a stage whose wall-clock `expires_at` has already passed is
/// refused, distinctly from every other reason.
///
/// Mutation (performed and reverted): in
/// `verify_deploy`, delete the `if proto::frame::now_ms() >= meta.expires_at`
/// block. Run: this test's already-expired stage verified `Ok` instead of
/// returning `Expired`. Reverted after confirming the failure.
#[test]
fn an_expired_stage_is_refused() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x08, 64);
    // Already expired by a wide margin -- no race with "now" needed.
    let meta = stage(&store, &hex_id(0xdd, 32), &sha256, 1);
    let serial = store.peek_next_serial().unwrap();
    let payload = valid_payload(&meta, serial, &key);

    assert_eq!(verify_deploy(&store, &payload), Err(VerifyError::Expired));
}

/// Property: `action` must be exactly `"deploy"`.
///
/// Mutation (performed and reverted): in
/// `verify_deploy`, delete the `if action != DEPLOY_ACTION` block. Run: this
/// test's payload, whose `action` field is `"rollback"` (this round's other
/// named signed action string, so the mutation could not be caught by the
/// shape of a check meant for something else), verified `Ok` instead of
/// failing. Reverted after confirming the failure.
#[test]
fn a_wrong_action_word_is_refused() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x09, 64);
    let meta = stage(&store, &hex_id(0xee, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let mut payload = valid_payload(&meta, serial, &key);
    payload["action"] = json!("rollback");

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::WrongAction)
    );
}

/// Property: a payload missing a required field is refused as malformed,
/// naming the field, rather than panicking or defaulting.
///
/// Mutation: in `require_str`, change `.ok_or(VerifyError::Malformed {
/// field })` to `.unwrap_or("")`. Expected observation: this test's payload,
/// with `deploy_sig` removed entirely, would proceed with an empty
/// `deploy_sig`, which fails to base64-decode inside `any_signer_verifies`
/// and would surface as `BadSignature` instead of `Malformed` -- a real
/// behavior change (a caller can no longer tell "the phone sent something
/// unparseable" apart from "the phone sent a signature that just does not
/// verify"), even though this particular payload happens not to reach `Ok`.
#[test]
fn a_payload_missing_a_required_field_is_malformed() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x0a, 64);
    let meta = stage(&store, &hex_id(0xff, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let mut payload = valid_payload(&meta, serial, &key);
    payload.as_object_mut().unwrap().remove("deploy_sig");

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::Malformed {
            field: "deploy_sig"
        })
    );
}

/// Property: a `request_id` field that is a string but not 32 lowercase hex
/// characters is refused as the wrong shape, not silently treated as
/// "unknown request."
///
/// Mutation: in `require_hex`, change the length/alphabet check to accept
/// any non-empty string. Expected observation: this test's uppercase-hex
/// `request_id` (`WrongShape` today) would instead compare unequal to the
/// lowercase `meta.request_id` and surface as `NoSuchRequest` — a different,
/// less specific refusal reason for what is really a syntax problem.
#[test]
fn a_request_id_that_is_not_lowercase_hex_is_the_wrong_shape() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x0b, 64);
    // A byte whose hex digits include a letter, so `.to_uppercase()` below
    // actually changes the string -- an all-digit id (e.g. `0x10`) is
    // already identical uppercase and lowercase, and would not exercise
    // this check at all.
    let meta = stage(&store, &hex_id(0xac, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let mut payload = valid_payload(&meta, serial, &key);
    payload["request_id"] = json!(meta.request_id.to_uppercase());

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::WrongShape {
            field: "request_id"
        })
    );
}

// --------------------------------------------------- review follow-ups

/// Property: concurrent calls to `verify_deploy`
/// sharing one `Arc<Store>` no longer race. Before `Store::with_log_gate`
/// existed, a review reproduced this exact scenario — many threads calling
/// `verify_deploy` with the identical valid payload at (as close to) the same
/// instant as a `Barrier` can arrange — and got back `Ok` to more than one
/// caller, every round tried (20 out of 20). A second, independent half of
/// the same bug: `Store::append_log`'s write used to be two separate
/// `write_all` calls, so two concurrent appends could interleave into one
/// unparseable line that `Store::log_entries` then silently skipped,
/// erasing the `Approved` marker outright in some rounds (3 of 40) and
/// leaving the request re-verifiable indefinitely afterwards. See
/// `src/verify.rs`'s module doc for the fuller account.
///
/// Mutation (performed and reverted): in
/// `verify_deploy`, replace `store.with_log_gate(|| { ... })` with a direct,
/// unguarded call to `verify_deploy_gated(store, payload)` (removing the
/// gate entirely, while leaving `verify_deploy_gated` itself untouched). Run:
/// this test's assertion that exactly one thread receives `Ok` per round
/// failed — more than one thread returned `Ok` in the same round. Reverted
/// after confirming the failure.
#[test]
fn concurrent_verification_of_the_same_payload_is_not_a_race() {
    const ROUNDS: u8 = 5;
    const THREADS: usize = 8;

    for round in 0..ROUNDS {
        let (_dir, store) = temp_store();
        let store = Arc::new(store);
        let key = SigningKey::generate(&mut rand::rngs::OsRng);
        pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

        let sha256 = hex_id(0x0c, 64);
        let request_id = hex_id(round, 32);
        let meta = stage(&store, &request_id, &sha256, far_future());
        let serial = store.peek_next_serial().unwrap();
        let payload = Arc::new(valid_payload(&meta, serial, &key));

        let barrier = Arc::new(Barrier::new(THREADS));
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let store = Arc::clone(&store);
                let payload = Arc::clone(&payload);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    verify_deploy(&store, &payload)
                })
            })
            .collect();

        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let ok_count = results.iter().filter(|r| r.is_ok()).count();
        let spent_count = results
            .iter()
            .filter(|r| matches!(r, Err(VerifyError::RequestSpent)))
            .count();

        assert_eq!(
            ok_count, 1,
            "round {round}: exactly one of {THREADS} concurrent callers must win \
             the same valid payload; got {ok_count} successes: {results:?}"
        );
        assert_eq!(
            spent_count,
            THREADS - 1,
            "round {round}: every loser must see RequestSpent, never a second Ok \
             or any other error: {results:?}"
        );
    }
}

/// Property: a refusal is written to `log.jsonl` as a
/// `LogEvent::Refused` entry carrying the refusal's own `Display` text in
/// `detail`. An operator probed with forged `deploy_response`s used to have
/// no durable record that it happened at all.
///
/// Mutation (performed and reverted): in
/// `verify_deploy`, change `Err(err) => record_refusal(store, payload,
/// err),` to `Err(_) => {}` (drop the call entirely, changing nothing about
/// what is returned). Run: `log_entries()` after the refused call below came
/// back with no `Refused` entry at all, and this test's `assert_eq!(refused.
/// len(), 1, ...)` failed with `left: 0`. Reverted after confirming the
/// failure.
#[test]
fn a_refusal_is_recorded_in_the_log() {
    let (_dir, store) = temp_store();
    // Nothing pinned, nothing staged -- a well-formed but unknown request_id
    // is refused as NoSuchRequest, the ordinary shape of a probe against an
    // updater nobody has enrolled a deploy key against yet.
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    let bogus_request_id = hex_id(0x0d, 32);
    let bogus_sha256 = hex_id(0x0e, 64);
    let message = deploy_inner_string(&bogus_request_id, &bogus_sha256, 1);
    let sig = key.sign(message.as_bytes());
    let payload = json!({
        "action": "deploy",
        "request_id": bogus_request_id,
        "bundle_sha256": bogus_sha256,
        "serial": 1,
        "deploy_sig": B64.encode(sig.to_bytes()),
    });

    let result = verify_deploy(&store, &payload);
    assert_eq!(result, Err(VerifyError::NoSuchRequest));

    let entries = store.log_entries().unwrap();
    let refused: Vec<_> = entries
        .iter()
        .filter(|e| e.event == LogEvent::Refused)
        .collect();
    assert_eq!(
        refused.len(),
        1,
        "expected exactly one Refused entry: {entries:?}"
    );
    assert_eq!(refused[0].request_id, bogus_request_id);
    assert_eq!(
        refused[0].detail.as_deref(),
        Some("request_id does not name a pending or previously approved stage"),
        "expected the refusal's own Display text in detail, got {:?}",
        refused[0].detail
    );
}

/// Property: even if a small-order ("weak") ed25519 point
/// somehow ends up in `signers/` — written directly here, bypassing
/// `Store::promote_candidate`'s own refusal, specifically to isolate
/// `verify_strict`'s independent defense from that refusal (which has its
/// own dedicated test, `tests/store.rs::
/// promote_candidate_refuses_a_small_order_point`) — a fixed 64-byte
/// constant that forges a signature against it under non-strict verification
/// is refused. Reproduced as a genuine exploit before the fix: this
/// exact scenario, through the real `trust_candidate` -> `promote_candidate`
/// path (before that path itself refused weak keys), returned
/// `Ok(VerifiedDeploy{..})` for the forged constant with no secret involved
/// and no signature ever computed.
///
/// Mutation (performed and reverted): in
/// `any_signer_verifies`, change `key.verify_strict(message.as_bytes(),
/// signature)` back to `key.verify(message.as_bytes(), signature)` (the
/// non-strict check the fix replaced). Run: this test's forged
/// constant verified successfully and `verify_deploy` returned `Ok` instead
/// of `Err(BadSignature)`. Reverted after confirming the failure.
#[test]
fn a_forged_constant_against_a_weak_pinned_key_is_refused() {
    let (dir, store) = temp_store();

    // The identity point: `01` followed by 31 zero bytes.
    let weak_key_hex = format!("01{}", "00".repeat(31));
    let signers_dir = dir.path().join("signers");
    std::fs::create_dir_all(&signers_dir).unwrap();
    std::fs::write(signers_dir.join("deadbeef.pub"), &weak_key_hex).unwrap();

    let sha256 = hex_id(0x0f, 64);
    let meta = stage(&store, &hex_id(0x1a, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();

    // The forged constant: `01` followed by 63 zero bytes.
    let forged_sig_bytes: Vec<u8> = std::iter::once(0x01u8)
        .chain(std::iter::repeat_n(0u8, 63))
        .collect();
    let payload = json!({
        "action": "deploy",
        "request_id": meta.request_id,
        "bundle_sha256": sha256,
        "serial": serial,
        "deploy_sig": B64.encode(forged_sig_bytes),
    });

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::BadSignature),
        "a forged constant against a weak key must not verify under strict checking"
    );
}

/// Property: `deploy_sig` that is not valid base64 is
/// refused as `BadEncoding`, not `BadSignature` — a syntax fault the phone's
/// own encoding has, distinct from a cryptographic failure.
///
/// Mutation: in `decode_signature`, change the first `.map_err(|_|
/// bad_encoding())` to `.unwrap_or_default()` (silently treat undecodable
/// base64 as empty bytes rather than reporting the failure). Expected
/// observation: the empty byte vector then fails the *next* line's `[u8;
/// 64]` length conversion instead, which still maps to `bad_encoding()` in
/// this function specifically — so this exact mutation is actually caught by
/// this same test either way, which is a property of `decode_signature`
/// having two independent checks rather than one.
#[test]
fn a_deploy_sig_that_is_not_valid_base64_is_bad_encoding() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x1b, 64);
    let meta = stage(&store, &hex_id(0x1c, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let mut payload = valid_payload(&meta, serial, &key);
    payload["deploy_sig"] = json!("not valid base64 at all !!");

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::BadEncoding {
            field: "deploy_sig"
        })
    );
}

/// Property: `deploy_sig` that is valid base64 but does not
/// decode to exactly 64 bytes is also `BadEncoding`, not `BadSignature`.
///
/// Mutation (performed and reverted): in
/// `decode_signature`, delete the `let sig_bytes: [u8; 64] = sig_bytes.
/// try_into().map_err(|_| bad_encoding())?;` line's error path by replacing
/// it with `.unwrap_or([0u8; 64])` (silently pad/truncate to a dummy 64-byte
/// array instead of reporting the wrong length). Run: this test's 3-byte
/// `deploy_sig` no longer refused as `BadEncoding` — `decode_signature`
/// returned `Ok` with an all-zero signature, which then correctly failed
/// verification against the real pinned key and surfaced as `BadSignature`
/// instead. Reverted after confirming the failure.
#[test]
fn a_deploy_sig_of_the_wrong_decoded_length_is_bad_encoding() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x1d, 64);
    let meta = stage(&store, &hex_id(0x1e, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let mut payload = valid_payload(&meta, serial, &key);
    // Valid base64, but only 3 bytes once decoded -- nowhere near 64.
    payload["deploy_sig"] = json!(B64.encode([1u8, 2, 3]));

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::BadEncoding {
            field: "deploy_sig"
        })
    );
}

// --------------------------------------------------- further review follow-ups

/// Property: `proto::update::DeployResponseInner` (the pinned
/// envelope shape — see that type's own doc comment) and `verify_deploy`'s
/// own field extraction cannot silently diverge. Before this test, nothing
/// in the repository ever called both on the same payload and compared what
/// they said — they are two independent encodings of one wire format with
/// zero shared code, and `every_case_verdict_matches_what_the_real_parser_
/// does` in `crates/proto/tests/update_vectors.rs` only ever exercises
/// `DeployResponseInner` in isolation. This feeds every case in
/// `crates/proto/tests/vectors/proto-update/deploy_response_envelope.json`
/// — the same fixed case set `DeployResponseInner` is itself measured
/// against there — through both, on a fresh, empty `Store` (nothing pinned,
/// nothing staged), and requires them to agree on one specific question:
/// does the payload get past *shape* checking at all?
///
/// "Gets past shape checking" is `verify_deploy`'s own vocabulary: neither
/// `VerifyError::Malformed` (a required field missing or the wrong JSON
/// type — exactly what `DeployResponseInner`'s required, typed fields also
/// enforce) nor `VerifyError::WrongShape` (present, right JSON type, wrong
/// hex *content* — a constraint `DeployResponseInner`'s plain `String`
/// fields cannot represent at all, so this is the one place the two are
/// *expected* to differ in principle, though none of today's seven cases
/// exercises it — see the blind-spot note below). Every semantic and
/// cryptographic check beyond that (`WrongAction`, `NoPinnedSigner`,
/// `NoSuchRequest`, `RequestSpent`, `HashMismatch`, `SerialMismatch`,
/// `Expired`, `BadEncoding`, `BadSignature`, `StoreError`, or outright `Ok`)
/// counts as "got past shape checking" here — an empty store makes
/// `NoSuchRequest` the actual outcome for the one accept case, which is
/// fine: this test asks only the shape question, not the full verification
/// question.
///
/// **Known blind spot, disclosed rather than silently uncovered:** because
/// none of the seven vector cases presents a field that is the *correct*
/// JSON type but *invalid hex content* (every reject case here is missing or
/// wrong-typed; the one accept case's hex fields are genuinely valid 32/64
/// lowercase hex), a change that *loosens* `require_hex`'s content check —
/// accepting non-hex characters, say — would not be caught by this test
/// against this fixed case set. Closing that gap would mean either deciding
/// `DeployResponseInner` itself should start rejecting non-hex content (a
/// design question, not a bug, and outside what that change asked for)
/// or adding a case here whose two verdicts are expected to *disagree* by
/// design, which this test does not attempt.
///
/// Mutation 1 (performed and reverted): change
/// `REQUEST_ID_HEX_LEN` from `32` to `33`. Run: the `ordinary` case's
/// `request_id` (a genuine 32-character lowercase hex string) then fails
/// `require_hex`'s length check, so `verify_deploy` returns
/// `Err(WrongShape { field: "request_id" })` — a shape-level refusal — while
/// `DeployResponseInner` still accepts the same payload fine (it has no
/// length constraint at all). `got_past_shape_checking` becomes `false`
/// against `type_accepts == true`, and the assertion fails. Reverted after
/// confirming the failure.
///
/// Mutation 2 (performed and reverted): add
/// `#[serde(default)]` to `DeployResponseInner::serial`. Run: the
/// `missing_serial` case (built by removing `/serial` entirely) then parses
/// successfully as `DeployResponseInner` (defaulting to `0`) while
/// `verify_deploy`'s `require_u64` still refuses the same, genuinely
/// serial-less payload as `Err(Malformed { field: "serial" })` — unaffected,
/// since `verify.rs` was not touched. `type_accepts` flips to `true` against
/// `got_past_shape_checking == false`, and the assertion fails. Reverted
/// after confirming the failure. This mutation also makes the vector file's
/// own declared verdict disagree with `DeployResponseInner`, which the
/// earlier, narrower assertion in this test catches first — both failures
/// were observed; the vector-drift assertion fires first in file order.
#[test]
fn deploy_response_inner_and_verify_deploy_agree_on_shape() {
    let vectors_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("proto")
        .join("tests")
        .join("vectors")
        .join("proto-update")
        .join("deploy_response_envelope.json");
    let text = std::fs::read_to_string(&vectors_path)
        .unwrap_or_else(|e| panic!("could not read {}: {e}", vectors_path.display()));
    let suite: serde_json::Value = serde_json::from_str(&text).expect("valid vector JSON");
    let cases = suite["cases"].as_array().expect("a cases array");
    assert!(
        cases.len() >= 7,
        "expected at least the seven cases this test was written against; \
         if the vector file grew new cases, that is fine -- just confirm this \
         test's own reasoning still covers them"
    );

    let mut accept_seen = false;
    let mut reject_seen = false;

    for case in cases {
        let id = case["id"].as_str().expect("a case id");
        let body = case["input"]["json"].clone();
        let declared_accept = case["verdict"]["rust"]["outcome"] == "accept";
        if declared_accept {
            accept_seen = true;
        } else {
            reject_seen = true;
        }

        // Sanity check first: the vector file's own declared verdict should
        // already agree with DeployResponseInner (update_vectors.rs's own
        // drift gate and every_case_verdict_matches_what_the_real_parser_does
        // enforce this independently) -- checked again here so a failure of
        // this specific assertion is never mistaken for the cross-check
        // itself catching a divergence.
        let type_accepts = serde_json::from_value::<DeployResponseInner>(body.clone()).is_ok();
        assert_eq!(
            type_accepts, declared_accept,
            "{id}: the vector file's own declared verdict disagrees with \
             DeployResponseInner -- regenerate crates/proto/tests/vectors/"
        );

        let (_dir, store) = temp_store();
        let result = verify_deploy(&store, &body);
        let got_past_shape_checking = !matches!(
            result,
            Err(VerifyError::Malformed { .. }) | Err(VerifyError::WrongShape { .. })
        );

        assert_eq!(
            got_past_shape_checking,
            type_accepts,
            "{id}: DeployResponseInner and verify_deploy's shape checking disagree -- \
             DeployResponseInner {} this payload, but verify_deploy's result was {result:?}",
            if type_accepts { "accepted" } else { "rejected" },
        );
    }

    assert!(
        accept_seen,
        "the fixed case set must exercise at least one accept case"
    );
    assert!(
        reject_seen,
        "the fixed case set must exercise at least one reject case"
    );
}
