//! Integration tests for `crate::ceremony`, the desk key ceremony's two
//! delegations to `crate::store::Store`. Each test's doc comment states the
//! property it checks and the mutation that makes it fail.

use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::json;

use proto::update::deploy_inner_string;
use tunel_updated::ceremony;
use tunel_updated::store::{StagedMeta, Store};
use tunel_updated::verify::{verify_deploy, VerifyError};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
use base64::Engine as _;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn temp_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("open store");
    (dir, store)
}

fn write_temp_bundle(dir: &std::path::Path, contents: &[u8]) -> std::path::PathBuf {
    let path = dir.join("incoming.bundle");
    std::fs::write(&path, contents).unwrap();
    path
}

fn stage(store: &Store, request_id: &str, sha256: &str, expires_at: u64) -> StagedMeta {
    let scratch = tempfile::tempdir().unwrap();
    let bundle_path = write_temp_bundle(scratch.path(), b"pretend-bundle-bytes");
    let meta = StagedMeta {
        request_id: request_id.to_string(),
        sha256: sha256.to_string(),
        targets: vec![],
        staged_at: now_ms(),
        expires_at,
        provenance: "test harness".to_string(),
        claimed_commit: None,
        claimed_summary: None,
    };
    store.record_stage(meta.clone(), &bundle_path).unwrap();
    meta
}

fn valid_payload(meta: &StagedMeta, serial: u64, signing_key: &SigningKey) -> serde_json::Value {
    let message = deploy_inner_string(&meta.request_id, &meta.sha256, serial);
    let sig = signing_key.sign(message.as_bytes());
    json!({
        "action": "deploy",
        "request_id": meta.request_id,
        "bundle_sha256": meta.sha256,
        "serial": serial,
        "deploy_sig": B64.encode(sig.to_bytes()),
    })
}

fn far_future() -> u64 {
    now_ms() + 15 * 60 * 1000
}

/// Property: a deploy signed by a key that `ceremony::record_candidate` filed
/// as a candidate does **not** verify until `ceremony::promote` runs for the
/// same fingerprint, and verifies after it. This desk step is the purpose of
/// the ceremony. The test checks it through `verify::verify_deploy`, because
/// a `record_candidate` that trusted the key at once would still return a
/// valid fingerprint.
///
/// Mutation (performed and reverted): make `ceremony::record_candidate` call
/// `store.promote_candidate` on the fingerprint it filed before returning,
/// which skips the desk's `trust` step and writes the key straight into
/// `signers/`. Run: the first `verify_deploy` call, made before
/// `ceremony::promote`, verified `Ok` instead of being refused, because the
/// candidate was already trusted the instant it was filed.
/// Reverted after confirming the failure.
#[test]
fn a_deploy_signed_by_a_candidate_key_is_refused_until_trust_promotes_it_then_accepted() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    let deploy_pub_hex = hex::encode(key.verifying_key().as_bytes());

    let fingerprint = ceremony::record_candidate(&store, &deploy_pub_hex)
        .expect("filing a fresh candidate key must succeed");

    let sha256 = hex::encode([0xab; 32]);
    let meta = stage(&store, &hex::encode([0x11; 16]), &sha256, far_future());
    let serial = store.peek_next_serial().unwrap();
    let payload = valid_payload(&meta, serial, &key);

    // No key is pinned yet, so the refusal is `NoPinnedSigner`.
    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::NoPinnedSigner),
        "a candidate key must not verify a deploy before the desk promotes it"
    );

    ceremony::promote(&store, &fingerprint).expect("promoting the filed candidate must succeed");

    // The unchanged payload verifies. Only the promotion changed between the
    // two calls.
    let verified = verify_deploy(&store, &payload)
        .expect("the same payload must verify once its signer is promoted");
    assert_eq!(verified.request_id, meta.request_id);
}

/// Property: `ceremony::promote` calls `Store::promote_candidate`, so
/// promoting a fingerprint that was never filed as a candidate fails. The
/// `Store` refusal itself is covered by
/// `promote_candidate_without_a_submission_is_refused` in `tests/store.rs`.
///
/// Mutation: make `ceremony::promote` return `Ok(())` without calling
/// `store.promote_candidate`. Run: the `assert!(result.is_err())` fails.
/// Reverted after confirming the failure.
#[test]
fn promoting_a_fingerprint_with_no_filed_candidate_is_refused() {
    let (_dir, store) = temp_store();
    let result = ceremony::promote(&store, "deadbeef");
    assert!(
        result.is_err(),
        "promoting a fingerprint nothing ever filed as a candidate must fail"
    );
}

/// Property: recording the same key twice through
/// `ceremony::record_candidate` returns the same fingerprint, without an error
/// or a second fingerprint. This is `Store::trust_candidate`'s resubmission
/// rule, reached through the delegation.
///
/// Mutation: make `ceremony::record_candidate` derive its fingerprint from an
/// incrementing counter instead of calling `store.trust_candidate`. Run: the two
/// fingerprints differ and the `assert_eq!` fails.
/// Reverted after confirming the failure.
#[test]
fn recording_the_identical_candidate_key_twice_is_idempotent() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    let deploy_pub_hex = hex::encode(key.verifying_key().as_bytes());

    let first = ceremony::record_candidate(&store, &deploy_pub_hex).unwrap();
    let second = ceremony::record_candidate(&store, &deploy_pub_hex).unwrap();
    assert_eq!(first, second);
}
