//! Integration tests for `crate::ceremony` — the desk key ceremony's two
//! thin delegations to `crate::store::Store`. Each test's doc comment states
//! the property it holds and the mutation that would break it, per this
//! round's standing testing requirement.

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

// -------------------------------------------------------- required test
// (named directly by the task brief's own failing-state text)

/// Property: a deploy signed by a candidate key `ceremony::record_candidate`
/// just filed does **not** verify until `ceremony::promote` runs against the
/// same fingerprint, and does verify immediately afterward. This is the
/// desk gate the whole ceremony exists for — pinned end to end through
/// `verify::verify_deploy` itself, not merely against `ceremony`'s own
/// return values, since a mutation that made `record_candidate` trust
/// immediately could still return a plausible-looking fingerprint.
///
/// Mutation (performed and reverted; see the task report): change
/// `ceremony::record_candidate` to call `store.promote_candidate` on the
/// fingerprint it just filed, before returning — i.e. skip the desk's
/// `trust` step entirely, exactly the "write straight into `signers/`"
/// shortcut the brief names. Run: the first `verify_deploy` call below (
/// before this test's own call to `ceremony::promote`) verified `Ok`
/// instead of being refused, because the candidate was already trusted the
/// instant it was filed. Reverted after confirming the failure.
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

    // Before `promote`: a correctly signed payload from a key that has only
    // ever been filed as a candidate must not verify. `NoPinnedSigner` is
    // the exact refusal, since nothing is pinned yet at all.
    assert_eq!(
        verify_deploy(&store, &payload),
        Err(VerifyError::NoPinnedSigner),
        "a candidate key must not verify a deploy before the desk promotes it"
    );

    ceremony::promote(&store, &fingerprint).expect("promoting the filed candidate must succeed");

    // The exact same payload, unchanged, now verifies — nothing about the
    // signature or the staged bundle changed; only the desk's own decision
    // did.
    let verified = verify_deploy(&store, &payload)
        .expect("the same payload must verify once its signer is promoted");
    assert_eq!(verified.request_id, meta.request_id);
}

// ------------------------------------------------------- delegation tests

/// Property: `ceremony::promote` actually reaches `Store::promote_candidate`
/// rather than trivially succeeding — promoting a fingerprint nothing ever
/// filed as a candidate must fail, the same refusal
/// `Store::promote_candidate` itself gives (`tests/store.rs`'s own
/// `promote_candidate_without_a_submission_is_refused` covers the `Store`
/// half of this; this test covers that `ceremony::promote` is a real
/// delegation, not a stub).
///
/// Mutation: change `ceremony::promote` to `Ok(())` unconditionally, never
/// calling `store.promote_candidate`. Run: this test's `assert!(result.
/// is_err())` fails, since the stub always succeeds. Reverted after
/// confirming the failure.
#[test]
fn promoting_a_fingerprint_with_no_filed_candidate_is_refused() {
    let (_dir, store) = temp_store();
    let result = ceremony::promote(&store, "deadbeef");
    assert!(
        result.is_err(),
        "promoting a fingerprint nothing ever filed as a candidate must fail"
    );
}

/// Property: `ceremony::record_candidate` is idempotent for the identical
/// key — resubmitting it returns the same fingerprint rather than erroring
/// or minting a second one — matching `Store::trust_candidate`'s own
/// documented resubmission rule, reached through `ceremony`'s delegation.
///
/// Mutation: change `ceremony::record_candidate` to mint its own fingerprint
/// from an incrementing counter instead of delegating to
/// `store.trust_candidate`. Run: the second call's fingerprint differs from
/// the first, and the `assert_eq!` below fails. Reverted after confirming
/// the failure.
#[test]
fn recording_the_identical_candidate_key_twice_is_idempotent() {
    let (_dir, store) = temp_store();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    let deploy_pub_hex = hex::encode(key.verifying_key().as_bytes());

    let first = ceremony::record_candidate(&store, &deploy_pub_hex).unwrap();
    let second = ceremony::record_candidate(&store, &deploy_pub_hex).unwrap();
    assert_eq!(first, second);
}
