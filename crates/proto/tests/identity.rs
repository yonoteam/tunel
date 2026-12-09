use proto::identity::{signed_body, verify_body, Keys};

#[test]
fn sign_and_verify_roundtrip() {
    let keys = Keys::generate();
    let payload = serde_json::json!({"action": "stop", "model_id": "m1", "nonce": "n-1"});
    let body = signed_body(&keys, &payload);
    let sign_pub = keys.device_id();
    assert_eq!(verify_body(&sign_pub, &body), Some(payload));
}

#[test]
fn tampered_payload_rejected() {
    let keys = Keys::generate();
    let mut body = signed_body(&keys, &serde_json::json!({"action": "stop"}));
    body["payload"] = serde_json::json!(r#"{"action":"stop","model_id":"other"}"#);
    assert_eq!(verify_body(&keys.device_id(), &body), None);
}

#[test]
fn wrong_key_rejected() {
    let keys = Keys::generate();
    let body = signed_body(&keys, &serde_json::json!({"action": "stop"}));
    assert_eq!(verify_body(&Keys::generate().device_id(), &body), None);
}

#[test]
fn keys_persist_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys.json");
    let keys = Keys::generate();
    keys.save(&path).unwrap();
    let loaded = Keys::load(&path).unwrap();
    assert_eq!(loaded.device_id(), keys.device_id());
    assert_eq!(loaded.noise_pub, keys.noise_pub);
}

#[cfg(unix)]
#[test]
fn saved_key_file_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys.json");
    Keys::generate().save(&path).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

use proto::identity::{normalize_sign_pub, sign_pop, verify_pop};

#[test]
fn normalize_sign_pub_accepts_64_hex_lowercases_rejects_junk() {
    let up = "AB".repeat(32);
    assert_eq!(normalize_sign_pub(&up), Some("ab".repeat(32)));
    assert_eq!(normalize_sign_pub("xyz"), None);
    assert_eq!(normalize_sign_pub(&"a".repeat(63)), None);
    assert_eq!(normalize_sign_pub(&"a".repeat(65)), None);
    assert_eq!(normalize_sign_pub(&"g".repeat(64)), None);
}

#[test]
fn pop_roundtrips_and_rejects_tampering() {
    let keys = Keys::generate();
    let h = vec![7u8; 32];
    let pop = sign_pop(&keys, &h);
    assert!(verify_pop(&keys.device_id(), &h, &pop));
    assert!(!verify_pop(&keys.device_id(), &[9u8; 32], &pop));
    let other = Keys::generate();
    assert!(!verify_pop(&other.device_id(), &h, &pop));
    assert!(!verify_pop(&keys.device_id(), &h, "not-base64!!"));
}

/// A keys file written by `Keys::save` on ed25519-dalek 2.2 and snow 0.9,
/// before the move to ed25519-dalek 3 and snow 0.10, pasted verbatim. Every
/// server and `tunnel-cli` host holds one of these, so the new crates must read
/// it, derive the same `device_id` (the lowercase hex of the 32-byte verifying
/// key, which every enrolment and fingerprint is keyed by), write the same
/// 32-byte seed form back, and sign byte-identically: Ed25519 is deterministic,
/// so the recorded signature pins the whole signing path across versions.
/// Mutation, on the old crates: one changed byte of `sign_priv` (`ad` -> `ae`)
/// failed this test at the `device_id` assertion.
const OLD_KEYS_FILE: &str = r#"{
  "noise_priv": "7b37c5158f795f9c755de0620c96cf2bc5b9c64b014f04f8742d21f5ec85b5bc",
  "noise_pub": "e28af1e5fc727031591ee737e59447d8c18bc092c79924694ad91fb22d7c8d33",
  "sign_priv": "ad824aeaaefaaeb2fceef02ad1970ea35ba253b1e0ab836cc3bb2bc854a06005"
}"#;
const OLD_DEVICE_ID: &str = "88b84fab6bff4a1fd36680bbea7a32488ab149504f87ceef679ac8e6c873989e";
const OLD_PAYLOAD: &str =
    r#"{"action":"stop","issued_at":1764547200000,"model_id":"m1","nonce":"n-1"}"#;
const OLD_SIG: &str =
    "Sb8sUzcJfRnUCaoYdpNe67R5zlkT7earTnLg/46MaLMAjbU89UbBvX+19CqFFx2xzLaCD+BKViwcrMDFxnJsAQ==";

#[test]
fn a_keys_file_written_with_the_old_format_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys.json");
    std::fs::write(&path, OLD_KEYS_FILE).unwrap();
    let keys = Keys::load(&path).unwrap();
    assert_eq!(keys.device_id(), OLD_DEVICE_ID);

    let resaved = dir.path().join("resaved.json");
    keys.save(&resaved).unwrap();
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&resaved).unwrap()).unwrap();
    let original: serde_json::Value = serde_json::from_str(OLD_KEYS_FILE).unwrap();
    assert_eq!(written, original);

    let payload: serde_json::Value = serde_json::from_str(OLD_PAYLOAD).unwrap();
    let body = signed_body(&keys, &payload);
    assert_eq!(body["payload"], OLD_PAYLOAD);
    assert_eq!(body["sig"], OLD_SIG);
    assert_eq!(verify_body(OLD_DEVICE_ID, &body), Some(payload));
}

/// Device signatures keep the non-strict `verify` (`verify_body`, `verify_pop`
/// doc comments give the reason). The identity point as a key, with `01`
/// followed by 63 zero bytes as the signature, is the one pair that tells the
/// two checks apart: non-strict verification accepts it over any message and
/// `verify_strict` refuses it, so this test fails if either function turns
/// strict.
/// Observed mutations: `verify_strict` in place of `verify` in `verify_body`
/// failed this test at the `verify_body` assertion, and in `verify_pop` at the
/// `verify_pop` assertion. Every other test in this file still passed.
#[test]
fn device_signatures_keep_the_non_strict_policy() {
    use base64::Engine as _;
    use ed25519_dalek::{Signature, Verifier as _, VerifyingKey};

    let mut weak_key = [0u8; 32];
    weak_key[0] = 0x01;
    let mut forged = [0u8; 64];
    forged[0] = 0x01;
    let weak_hex = hex::encode(weak_key);
    let forged_b64 = base64::engine::general_purpose::STANDARD.encode(forged);

    // The pair discriminates only if the two checks really disagree on it.
    let key = VerifyingKey::from_bytes(&weak_key).unwrap();
    let sig = Signature::from_bytes(&forged);
    assert!(key.verify(b"any message", &sig).is_ok());
    assert!(key.verify_strict(b"any message", &sig).is_err());

    let payload = serde_json::json!({"action": "stop", "model_id": "m1", "nonce": "n-1"});
    let body = serde_json::json!({"payload": payload.to_string(), "sig": forged_b64});
    assert_eq!(
        verify_body(&weak_hex, &body),
        Some(payload),
        "verify_body turned strict"
    );
    assert!(
        verify_pop(&weak_hex, &[7u8; 32], &forged_b64),
        "verify_pop turned strict"
    );
}
