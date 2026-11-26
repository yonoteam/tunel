use proto::identity::{verify_pop, Keys};

#[test]
fn build_pair_payload_signs_the_handshake_hash() {
    let keys = Keys::generate();
    let h = vec![3u8; 32];
    let p = client_core::build_pair_payload(&keys, "tok", "iphone", &h);
    assert_eq!(p.token, "tok");
    assert_eq!(p.name, "iphone");
    assert_eq!(p.sign_pub, keys.device_id());
    assert!(verify_pop(&p.sign_pub, &h, &p.pop));
}

// Do not add a mock server here. Keep pairing and encrypted round-trip coverage
// against the live `tunneld` in `crates/tunneld/tests/e2e.rs`. A mock server can
// accept the client's own protocol mistakes. It previously passed with the incompatible
// `Hello::Pair { token, name, sign_pub }` and a `pair()` return type of
// `(Client, Vec<u8>)`, while neither real endpoint used those contracts.
