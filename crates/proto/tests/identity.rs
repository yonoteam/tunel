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
    let up = "AB".repeat(32); // 64 hex, uppercase
    assert_eq!(normalize_sign_pub(&up), Some("ab".repeat(32)));
    assert_eq!(normalize_sign_pub("xyz"), None);
    assert_eq!(normalize_sign_pub(&"a".repeat(63)), None);
    assert_eq!(normalize_sign_pub(&"a".repeat(65)), None);
    assert_eq!(normalize_sign_pub(&"g".repeat(64)), None); // non-hex
}

#[test]
fn pop_roundtrips_and_rejects_tampering() {
    let keys = Keys::generate();
    let h = vec![7u8; 32];
    let pop = sign_pop(&keys, &h);
    assert!(verify_pop(&keys.device_id(), &h, &pop));
    // wrong hash fails
    assert!(!verify_pop(&keys.device_id(), &[9u8; 32], &pop));
    // wrong key fails
    let other = Keys::generate();
    assert!(!verify_pop(&other.device_id(), &h, &pop));
    // garbage pop fails
    assert!(!verify_pop(&keys.device_id(), &h, "not-base64!!"));
}
