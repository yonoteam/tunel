//! Verification tests sign canonical inner messages with ed25519 keys and
//! submit JSON payloads against an on-disk `Store`. Staging fixtures control
//! the recorded hash directly to isolate verification from bundle parsing.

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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn temp_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    (dir, store)
}

/// The helper pins signers through the same candidate promotion API as the desk
/// command, rather than bypassing its checks with a direct file write.
fn pin_signer(store: &Store, verifying_key_hex: &str) {
    let fingerprint = store.trust_candidate(verifying_key_hex).unwrap();
    store.promote_candidate(&fingerprint).unwrap();
}

fn write_temp_bundle(dir: &std::path::Path, contents: &[u8]) -> std::path::PathBuf {
    let path = dir.join("incoming.bundle");
    std::fs::write(&path, contents).unwrap();
    path
}

/// The helper records the caller's hash without running bundle validation.
/// These tests isolate verification against stored metadata. Socket staging and bundle
/// parsing are covered in `tests/stage.rs` and `tests/bundle.rs`.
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

/// Control claimed JSON fields separately from the signed fields to test
/// comparisons against the store independently of signature validity.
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

#[test]
fn a_correctly_signed_current_payload_verifies() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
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

/// The test keeps the signature valid over the stored hash while changing only
/// the claim. The explicit comparison must return `HashMismatch`. Reconstruction
/// uses the stored fields, so removing that comparison would accept the
/// payload. With a matching claim, signing a different hash would instead
/// test `BadSignature`.
/// Observed mutation: removing the `constant_time_eq` hash-refusal block in
/// `verify_deploy_gated` accepted the tampered claim.
#[test]
fn a_payload_whose_claimed_hash_is_one_byte_off_is_refused() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0xab, 64);
    let meta = stage(&store, &hex_id(0x22, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();

    // Change one claimed hex character while signing the original values.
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

    let correct = valid_payload(&meta, serial, &key);
    assert!(verify_deploy(&store, &correct).is_ok());
}

/// Verification itself records approval. Replaying the payload must return
/// `RequestSpent` even before installation consumes the stage.
/// Observed mutation: changing `already_approved`'s
/// `LogEvent::Approved | LogEvent::Installed` match to a nonmatching event
/// accepted the second verification instead of returning `RequestSpent`.
#[test]
fn a_payload_replayed_after_the_first_successful_verification_is_spent() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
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

/// Check `RequestSpent` after consumption too. The logged approval must take
/// precedence over `NoSuchRequest` once nothing is pending.
#[test]
fn a_payload_replayed_after_the_stage_was_consumed_is_still_spent() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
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

/// The store permits reuse of an id once its pending slot is clear. A valid
/// signature for hash H1 must not approve hash H2 subsequently staged under
/// that id.
///
/// The explicit comparison returns `HashMismatch` before signature checking.
/// At reconstruction, the request id, hash, and serial already equal the
/// store's values. This scenario therefore cannot distinguish reconstruction
/// from the store from reconstruction using the checked claims. The separate
/// tampered hash and serial cases detect removal of those comparisons.
/// The tampered hash and serial tests were each observed to fail with their
/// respective `HashMismatch` and `SerialMismatch` guards removed.
#[test]
fn a_stale_signature_over_a_superseded_bundle_is_refused() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let request_id = hex_id(0x55, 32);
    let original_sha256 = hex_id(0x01, 64);
    let meta = stage(&store, &request_id, &original_sha256, far_future());
    let serial = store.peek_next_serial().unwrap();

    let payload = valid_payload(&meta, serial, &key);

    // Reuse the id after clearing the slot. The store retains no stage-id
    // history, so verification must detect the superseded hash.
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

/// A claimed id can match the pending stage while the signature covers an
/// unrelated id. Checking the claim does not replace cryptographic binding to
/// that id, and verification must return `BadSignature`.
#[test]
fn a_signature_computed_over_a_different_request_id_is_refused() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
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

/// An unpinned signer with another key pinned must yield `BadSignature`. An
/// empty pinned set is a separate `NoPinnedSigner` case.
/// Observed mutation: returning `true` for the first pinned key in
/// `any_signer_verifies`, regardless of verification, accepted the unpinned
/// key's signature.
#[test]
fn a_valid_signature_from_an_unpinned_key_is_refused() {
    let (_dir, store) = temp_store();
    let pinned_key = proto::identity::new_signing_key();
    let unpinned_key = proto::identity::new_signing_key();
    pin_signer(&store, &hex::encode(pinned_key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x04, 64);
    let meta = stage(&store, &hex_id(0x77, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let payload = valid_payload(&meta, serial, &unpinned_key);

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::BadSignature)
    );
}

/// An empty pinned set must refuse rather than trust the first response.
/// Observed mutation: removing the `pinned.is_empty()` guard still refused
/// because no key verified, but returned `BadSignature` instead of the
/// required `NoPinnedSigner`.
#[test]
fn no_pinned_signer_at_all_is_refused_distinctly() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();

    let sha256 = hex_id(0x05, 64);
    let meta = stage(&store, &hex_id(0x88, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let payload = valid_payload(&meta, serial, &key);

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::NoPinnedSigner)
    );
}

/// Predicted mutation, not run: removing the pending-id match would reach
/// signature checking and return `BadSignature`, because the payload signs
/// an unrelated id. This case checks `NoSuchRequest` specifically and does
/// not establish that the id match is the only forgery defense.
#[test]
fn an_unknown_request_id_is_refused() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x06, 64);
    let meta = stage(&store, &hex_id(0xaa, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let unrelated_request_id = hex_id(0xbb, 32);

    let payload = signed_payload(
        &unrelated_request_id,
        &sha256,
        serial,
        &unrelated_request_id,
        &sha256,
        serial,
        &key,
    );
    let _ = meta;

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::NoSuchRequest)
    );
}

/// Sign the store's serial but claim a different one. Reconstruction does not
/// use the claim, so removing the explicit comparison would accept the
/// payload instead of returning `SerialMismatch`.
/// Observed mutation: removing `verify_deploy_gated`'s
/// `claimed_serial != current_serial` refusal accepted the payload.
#[test]
fn a_claimed_serial_that_does_not_match_the_store_is_refused() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x07, 64);
    let meta = stage(&store, &hex_id(0xcc, 32), &sha256, far_future());
    let real_serial = store.peek_next_serial().unwrap();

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

#[test]
fn an_expired_stage_is_refused() {
    // Observed mutation: removing `verify_deploy_gated`'s
    // `proto::frame::now_ms() >= meta.expires_at` refusal accepted the expired
    // stage instead of returning `Expired`.
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x08, 64);
    // Use an expiry far in the past to avoid racing the current clock.
    let meta = stage(&store, &hex_id(0xdd, 32), &sha256, 1);
    let serial = store.peek_next_serial().unwrap();
    let payload = valid_payload(&meta, serial, &key);

    assert_eq!(verify_deploy(&store, &payload), Err(VerifyError::Expired));
}

#[test]
fn a_wrong_action_word_is_refused() {
    // Use a string-valued `rollback` action with an otherwise valid signature
    // so field-type checks cannot reject it. Observed mutation: removing the
    // `action != DEPLOY_ACTION` refusal accepted this payload.
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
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

/// A missing signature is `Malformed`, distinct from encoding or verification
/// failure. Predicted mutation, not run: replacing `require_str`'s error
/// return with `unwrap_or("")` would produce `BadEncoding`. Empty base64
/// decodes but has the wrong signature length.
#[test]
fn a_payload_missing_a_required_field_is_malformed() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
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

/// The verifier rejects uppercase hex as `WrongShape` before looking up the
/// request.
/// Predicted mutation, not run: making `require_hex` accept any nonempty
/// string would instead report `NoSuchRequest` for the uppercase id.
#[test]
fn a_request_id_that_is_not_lowercase_hex_is_the_wrong_shape() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x0b, 64);
    // Include a hexadecimal letter so uppercasing changes the id. An
    // all-digit id would not exercise this check.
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

/// The log gate must cover both the approval check and its append so
/// concurrent callers cannot approve the same request. Unguarded verification
/// returned multiple successes in all twenty measured iterations. Removing
/// the `store.with_log_gate` wrapper and calling `verify_deploy_gated`
/// directly was also observed to produce multiple successes in this test,
/// failing the assertion that exactly one thread receives `Ok` per iteration.
///
/// Log appends must also keep JSON and its newline in one `write_all`:
/// interleaved, unparseable entries are skipped by `log_entries`, which can
/// erase the `Approved` marker and permit replay. Direct append concurrency
/// is tested separately in `tests/store.rs`. Split writes lost entries in
/// three of forty measured iterations before the single-write change.
#[test]
fn concurrent_verification_of_the_same_payload_is_not_a_race() {
    const ROUNDS: u8 = 5;
    const THREADS: usize = 8;

    for round in 0..ROUNDS {
        let (_dir, store) = temp_store();
        let store = Arc::new(store);
        let key = proto::identity::new_signing_key();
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

/// Persist refusal details so forged deploy responses leave a durable record.
/// Observed mutation: dropping `record_refusal` left the return value intact
/// but produced no `LogEvent::Refused`, failing the log-count assertion.
#[test]
fn a_refusal_is_recorded_in_the_log() {
    let (_dir, store) = temp_store();
    // An unknown request on an unprovisioned updater fails as
    // `NoSuchRequest`, before checking the empty pinned set.
    let key = proto::identity::new_signing_key();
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

/// Write a weak key directly to isolate strict verification from promotion's
/// independent weak-key check. Under non-strict verification, the
/// identity-point key accepts this constant signature for any message without
/// a secret. Observed mutation: replacing `verify_strict` with `verify` in
/// `any_signer_verifies` accepted the forged constant in this test.
#[test]
fn a_forged_constant_against_a_weak_pinned_key_is_refused() {
    let (dir, store) = temp_store();

    // The identity point encodes as `01` followed by 31 zero bytes.
    let weak_key_hex = format!("01{}", "00".repeat(31));
    let signers_dir = dir.path().join("signers");
    std::fs::create_dir_all(&signers_dir).unwrap();
    std::fs::write(signers_dir.join("deadbeef.pub"), &weak_key_hex).unwrap();

    let sha256 = hex_id(0x0f, 64);
    let meta = stage(&store, &hex_id(0x1a, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();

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

/// Invalid base64 must return `BadEncoding` before cryptographic checks.
/// Observed mutation: replacing `decode_signature`'s base64 error return with
/// `unwrap_or_default()` still returned `BadEncoding` at the independent
/// length check, and every test in this file passed, so this case cannot
/// distinguish that mutation.
#[test]
fn a_deploy_sig_that_is_not_valid_base64_is_bad_encoding() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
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

/// Valid base64 with the wrong decoded length is `BadEncoding` too.
/// Observed mutation: substituting `unwrap_or([0u8; 64])` for the length
/// conversion's error return in `decode_signature` yielded `BadSignature`
/// instead, failing the exact error assertion.
#[test]
fn a_deploy_sig_of_the_wrong_decoded_length_is_bad_encoding() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x1d, 64);
    let meta = stage(&store, &hex_id(0x1e, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let mut payload = valid_payload(&meta, serial, &key);
    payload["deploy_sig"] = json!(B64.encode([1u8, 2, 3]));

    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::BadEncoding {
            field: "deploy_sig"
        })
    );
}

/// The group order `L` of Ed25519, little-endian: `2^252 +
/// 27742317777372353535851937790883648493`.
const ED25519_L: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
];

/// `y = 2` with the sign bit clear. No point on Ed25519 has this `y`, so the
/// encoding does not decompress, yet it is 32 well-formed bytes (64 hex
/// characters).
const NOT_A_POINT: [u8; 32] = {
    let mut b = [0u8; 32];
    b[0] = 0x02;
    b
};

/// A signature whose scalar `s` is replaced by `s + L` is the same value mod
/// `L` but not canonical. It is 64 well-formed bytes, so the scalar check
/// inside verification refuses it as `BadSignature`, never `BadEncoding`.
/// The unaltered signature then verifies, so only the scalar decided.
/// Observed mutation: a canonical-scalar check added to `decode_signature`
/// (`s >= L` returned `BadEncoding`) failed this test. Every other test in
/// this file still passed.
#[test]
fn a_non_canonical_scalar_is_bad_signature_not_bad_encoding() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));

    let sha256 = hex_id(0x2b, 64);
    let meta = stage(&store, &hex_id(0x2c, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let message = deploy_inner_string(&meta.request_id, &sha256, serial);
    let sig = key.sign(message.as_bytes()).to_bytes();

    // s < L < 2^253, so s + L fits in the 32 little-endian scalar bytes.
    let mut tampered = sig;
    let mut carry = 0u16;
    for (byte, l) in tampered[32..].iter_mut().zip(ED25519_L) {
        let sum = u16::from(*byte) + u16::from(l) + carry;
        *byte = sum as u8;
        carry = sum >> 8;
    }
    assert_eq!(carry, 0);

    let mut payload = valid_payload(&meta, serial, &key);
    payload["deploy_sig"] = json!(B64.encode(tampered));
    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::BadSignature)
    );

    payload["deploy_sig"] = json!(B64.encode(sig));
    assert!(verify_deploy(&store, &payload).is_ok());
}

/// A signature whose `R` does not decode as a curve point is 64 well-formed
/// bytes as well, so it is `BadSignature`, never `BadEncoding`.
/// Observed mutation: a point-decoding check added to `decode_signature`
/// (`R` failing `VerifyingKey::from_bytes` returned `BadEncoding`) failed this
/// test. Every other test in this file still passed.
#[test]
fn an_undecodable_r_is_bad_signature_not_bad_encoding() {
    let (_dir, store) = temp_store();
    let key = proto::identity::new_signing_key();
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));
    assert!(ed25519_dalek::VerifyingKey::from_bytes(&NOT_A_POINT).is_err());

    let sha256 = hex_id(0x2d, 64);
    let meta = stage(&store, &hex_id(0x2e, 32), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let message = deploy_inner_string(&meta.request_id, &sha256, serial);
    let mut sig = key.sign(message.as_bytes()).to_bytes();
    sig[..32].copy_from_slice(&NOT_A_POINT);

    let mut payload = valid_payload(&meta, serial, &key);
    payload["deploy_sig"] = json!(B64.encode(sig));
    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::BadSignature)
    );
}

/// A deploy approval made by the phone's own code (`pwa/src/deploy-identity.ts`,
/// with its vendored noble Ed25519) verifies with the real updater. The fixture
/// was produced once by that code; `pwa/test/deploy-identity.test.ts` reproduces
/// the signature and fingerprint from the same file, so a change on either side
/// fails one of the two tests. The key is pinned through `trust_candidate`, as
/// the desk does, and the fingerprint it returns must be the one the phone shows.
/// Observed mutation: one changed byte of the fixture's `deploy_sig` gave
/// `BadSignature` and failed this test.
#[test]
fn a_deploy_signature_made_by_the_phone_verifies() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/phone-deploy-signature.json")).unwrap();
    let field = |name: &str| fixture[name].as_str().unwrap().to_string();
    let serial = fixture["serial"].as_u64().unwrap();

    // The seed and its public key were both written by the phone's code;
    // deriving one from the other here checks they belong together.
    let seed: [u8; 32] = hex::decode(field("seed_hex")).unwrap().try_into().unwrap();
    let derived = SigningKey::from_bytes(&seed).verifying_key();
    assert_eq!(hex::encode(derived.as_bytes()), field("public_hex"));

    let request_id = field("request_id");
    let sha256 = field("bundle_sha256");
    assert_eq!(
        deploy_inner_string(&request_id, &sha256, serial),
        field("inner")
    );

    let (_dir, store) = temp_store();
    let fingerprint = store.trust_candidate(&field("public_hex")).unwrap();
    assert_eq!(fingerprint, field("fingerprint"));
    store.promote_candidate(&fingerprint).unwrap();

    stage(&store, &request_id, &sha256, far_future());
    assert_eq!(store.peek_next_serial().unwrap(), serial);
    let payload = json!({
        "action": "deploy",
        "request_id": request_id,
        "bundle_sha256": sha256,
        "serial": serial,
        "deploy_sig": field("deploy_sig"),
    });
    let verified = verify_deploy(&store, &payload).expect("the phone's signature verifies");
    assert_eq!(verified.request_id, request_id);
    assert_eq!(verified.serial, serial);
}

/// Compare the independent envelope parser and verifier using
/// `crates/proto/tests/vectors/proto-update/deploy_response_envelope.json`.
/// Shape failure means `Malformed` for missing or mistyped required fields,
/// or `WrongShape` for invalid hex content. An empty store returns
/// `NoSuchRequest` for the accepting vector, which counts as passing shape
/// checks, as do other semantic and cryptographic refusals.
///
/// The vectors do not cover valid JSON string fields with invalid hex
/// content. The envelope type uses plain `String` fields, while verification
/// also checks length and alphabet. Those inputs would differ by design, and
/// this comparison does not establish the verifier's full hex-validation
/// contract.
///
/// Observed mutations: changing `REQUEST_ID_HEX_LEN` from 32 to 33 failed on
/// the `ordinary` vector. Verification returned
/// `Err(WrongShape { field: "request_id" })` while `DeployResponseInner`
/// accepted the payload, so `got_past_shape_checking == false` disagreed with
/// `type_accepts == true` and the assertion failed.
/// Adding `#[serde(default)]` to `DeployResponseInner::serial` made
/// `missing_serial` parse successfully with serial `0`, while verification
/// still returned `Err(Malformed { field: "serial" })`. The assertion failed
/// with `type_accepts == true` and `got_past_shape_checking == false`. Both
/// that failure and the vector-verdict failure were observed. The
/// vector-verdict assertion failed first in file order.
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

        // Check the declared vector verdict separately so stale vectors
        // cannot be mistaken for a disagreement between the parser and
        // verifier.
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

/// Every refusal names its cause in one closed word, and each word belongs
/// to the refused vocabulary a device has sentences for.
///
/// Mutation: map `Expired` to `invalid` in `VerifyError::reason_word`. Run:
/// the `Expired` case fails.
#[test]
fn verify_refusal_reason_words() {
    use proto::update::deploy_reason as w;
    let cases: Vec<(VerifyError, &str)> = vec![
        (VerifyError::Expired, w::EXPIRED),
        (VerifyError::RequestSpent, w::ALREADY_USED),
        (VerifyError::NoSuchRequest, w::NOT_WAITING),
        (VerifyError::BadSignature, w::KEY_NOT_TRUSTED),
        (VerifyError::NoPinnedSigner, w::KEY_NOT_TRUSTED),
        (VerifyError::Malformed { field: "serial" }, w::INVALID),
        (
            VerifyError::WrongShape {
                field: "request_id",
            },
            w::INVALID,
        ),
        (VerifyError::WrongAction, w::INVALID),
        (
            VerifyError::BadEncoding {
                field: "deploy_sig",
            },
            w::INVALID,
        ),
        (VerifyError::HashMismatch, w::MISMATCH),
        (VerifyError::SerialMismatch, w::MISMATCH),
        (VerifyError::StoreError("disk".into()), w::INTERNAL),
    ];
    for (err, word) in cases {
        assert_eq!(err.reason_word(), word, "{err:?}");
        assert!(w::REFUSED.contains(&word), "{word} is not a refused word");
    }
}
