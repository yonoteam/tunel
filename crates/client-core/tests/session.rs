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

// The full pair and encrypted round trip is exercised against a live
// `tunneld` in `crates/tunneld/tests/e2e.rs`. Do not reintroduce a
// hand-rolled mock server here: the one that used to live in this file went
// on passing against a wire format neither side spoke any more — a
// struct-variant `Hello::Pair { token, name, sign_pub }` and a `pair()`
// returning `(Client, Vec<u8>)` — because a mock server agrees with whatever
// the client sends it.
