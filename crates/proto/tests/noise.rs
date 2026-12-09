use proto::identity::Keys;
use proto::noise::Handshake;

fn run_xx(server: &Keys, client: &Keys) -> (proto::noise::Session, proto::noise::Session, Vec<u8>) {
    let mut i = Handshake::xx_initiator(&client.noise_priv).unwrap();
    let mut r = Handshake::xx_responder(&server.noise_priv).unwrap();
    let m1 = i.write().unwrap();
    r.read(&m1).unwrap();
    let m2 = r.write().unwrap();
    i.read(&m2).unwrap();
    let m3 = i.write().unwrap();
    r.read(&m3).unwrap();
    let seen_client_pub = r.remote_static().unwrap();
    (
        i.into_session().unwrap(),
        r.into_session().unwrap(),
        seen_client_pub,
    )
}

#[test]
fn xx_handshake_pins_client_and_transports_both_ways() {
    let (server, client) = (Keys::generate(), Keys::generate());
    let (mut ci, mut sr, seen) = run_xx(&server, &client);
    assert_eq!(seen, client.noise_pub);
    let ct = ci.encrypt(b"stop m1").unwrap();
    assert_eq!(sr.decrypt(&ct).unwrap(), b"stop m1");
    let ct2 = sr.encrypt(b"ack").unwrap();
    assert_eq!(ci.decrypt(&ct2).unwrap(), b"ack");
}

#[test]
fn ik_reconnect_succeeds_with_pinned_server_key() {
    let (server, client) = (Keys::generate(), Keys::generate());
    let mut i = Handshake::ik_initiator(&client.noise_priv, &server.noise_pub).unwrap();
    let mut r = Handshake::ik_responder(&server.noise_priv).unwrap();
    let m1 = i.write().unwrap();
    r.read(&m1).unwrap();
    assert_eq!(r.remote_static().unwrap(), client.noise_pub);
    let m2 = r.write().unwrap();
    i.read(&m2).unwrap();
    let (mut cs, mut ss) = (i.into_session().unwrap(), r.into_session().unwrap());
    let ct = cs.encrypt(b"hello").unwrap();
    assert_eq!(ss.decrypt(&ct).unwrap(), b"hello");
}

#[test]
fn ik_with_wrong_server_key_fails() {
    let (server, client, wrong) = (Keys::generate(), Keys::generate(), Keys::generate());
    let mut i = Handshake::ik_initiator(&client.noise_priv, &wrong.noise_pub).unwrap();
    let mut r = Handshake::ik_responder(&server.noise_priv).unwrap();
    let m1 = i.write().unwrap();
    assert!(r.read(&m1).is_err());
}

#[test]
fn tampered_transport_message_fails() {
    let (server, client) = (Keys::generate(), Keys::generate());
    let (mut ci, mut sr, _) = run_xx(&server, &client);
    let mut ct = ci.encrypt(b"secret").unwrap();
    let last = ct.len() - 1;
    ct[last] ^= 0xff;
    assert!(sr.decrypt(&ct).is_err());
}

#[test]
fn xx_carries_payload_and_agrees_on_hash_after_msg2() {
    let ini_kp = snow::Builder::new(proto::noise::XX.parse().unwrap())
        .generate_keypair()
        .unwrap();
    let res_kp = snow::Builder::new(proto::noise::XX.parse().unwrap())
        .generate_keypair()
        .unwrap();

    let mut ini = Handshake::xx_initiator(&ini_kp.private).unwrap();
    let mut res = Handshake::xx_responder(&res_kp.private).unwrap();

    let m1 = ini.write_payload(&[]).unwrap();
    assert!(res.read_payload(&m1).unwrap().is_empty());
    let m2 = res.write_payload(&[]).unwrap();
    assert!(ini.read_payload(&m2).unwrap().is_empty());

    // The device's proof of possession signs this hash, so both sides must
    // hold the same value after message 2.
    let h_ini = ini.handshake_hash();
    let h_res = res.handshake_hash();
    assert_eq!(h_ini, h_res, "handshake hash must match after msg2");
    assert_eq!(h_ini.len(), 32);

    let payload = b"token-and-pop-go-here";
    let m3 = ini.write_payload(payload).unwrap();
    assert_eq!(res.read_payload(&m3).unwrap(), payload);
}

/// A Noise static private key must be exactly 32 bytes. `snow` 0.9 accepted a
/// 31-byte key and zero-padded it into a different key (measured on 0.9.6
/// before the move to 0.10: `xx_responder` returned `Ok`), so a damaged
/// `noise_priv` in a keys file produced a working handshake under the wrong
/// identity. `snow` 0.10 refuses it when the handshake is built, and this pins
/// that refusal. Mutation: zero-padding the key to 32 bytes inside
/// `xx_responder`, as 0.9 did, failed this test.
#[test]
fn a_short_local_key_is_refused() {
    assert!(Handshake::xx_responder(&[7u8; 31]).is_err());
}
