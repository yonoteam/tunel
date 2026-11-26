use tunneld::pairing_bundle::{sha256_fingerprint, PairingBundle};

fn bundle() -> PairingBundle {
    PairingBundle {
        token: "tok".into(),
        server_pub_hex: "ab".repeat(32),
        ca_fingerprint: None,
        ws_url: "wss://10.7.0.1/ws".into(),
        wg_endpoint: "vpn.example.com:51820".into(),
        wg_subnet_base: "10.7.0".into(),
    }
}

#[test]
fn bundle_roundtrips_through_qr_payload() {
    let b = bundle();
    let s = b.to_qr_payload();
    let back = PairingBundle::from_qr_payload(&s).unwrap();
    assert_eq!(back, b);
}

/// Pairing authenticates the pinned Noise static key against `server_pub_hex` before msg3.
/// The app does not verify a CA fingerprint from the QR. Omitting that field avoids
/// implying a verification step and reduces QR density. Removing `skip_serializing_if`
/// makes this test fail.
#[test]
fn the_qr_payload_carries_no_ca_fingerprint() {
    let payload = bundle().to_qr_payload();
    assert!(
        !payload.contains("ca_fingerprint"),
        "the QR still carries a fingerprint nothing checks: {payload}"
    );
    // An explicitly populated fingerprint must also be omitted on serialization.
    let mut carried = bundle();
    carried.ca_fingerprint = Some("cd".repeat(32));
    assert!(!carried.to_qr_payload().contains("ca_fingerprint"));
}

/// Printed QRs cannot be updated with the app. Accept the legacy CA field while preserving
/// the remaining bundle fields.
///
/// Mutation: remove `#[serde(default)]` — this fails, and the failure is an
/// operator holding a QR the app refuses to read.
#[test]
fn a_qr_printed_before_this_change_still_parses() {
    let old = serde_json::json!({
        "token": "tok",
        "server_pub_hex": "ab".repeat(32),
        "ca_fingerprint": "cd".repeat(32),
        "ws_url": "wss://10.7.0.1/ws",
        "wg_endpoint": "vpn.example.com:51820",
        "wg_subnet_base": "10.7.0",
    })
    .to_string();
    let back = PairingBundle::from_qr_payload(&old).expect("an old QR must still parse");
    assert_eq!(back.token, "tok");
    assert_eq!(back.ws_url, "wss://10.7.0.1/ws");
    assert_eq!(back.wg_subnet_base, "10.7.0");
}

#[test]
fn fingerprint_is_stable_lowercase_hex() {
    let pem = b"-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";
    let fp = sha256_fingerprint(pem);
    assert_eq!(fp.len(), 64);
    assert_eq!(fp, fp.to_lowercase());
    assert_eq!(fp, sha256_fingerprint(pem));
}

#[test]
fn fingerprint_falls_back_to_raw_bytes_for_non_pem_not_empty_hash() {
    use sha2::{Digest, Sha256};
    let garbage = b"not a pem file at all, just bytes 12345";
    let mut h = Sha256::new();
    h.update(garbage);
    let expected = hex::encode(h.finalize());
    assert_eq!(
        tunneld::pairing_bundle::sha256_fingerprint(garbage),
        expected
    );
    // Invalid PEM must hash its raw bytes rather than the empty decoded buffer.
    assert_ne!(
        tunneld::pairing_bundle::sha256_fingerprint(garbage),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}
