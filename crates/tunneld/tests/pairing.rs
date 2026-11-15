//! Pairing by a code, end to end: a real `tunneld`, a phone speaking the real
//! `pair_request` handshake over `/ws`, and the desk speaking `admin.sock`.
//! Also the server-key route the phone pins from, and the paste flow beside it.

use futures_util::{SinkExt, StreamExt};
use proto::frame::{now_ms, Frame, PROTO_V};
use proto::identity::Keys;
use proto::noise::{Handshake, Session};
use proto::testing::{wait_async, window_async, WAIT};
use proto::wire::{ClientMsg, Hello, PairRefusal, PairRequestPayload, ServerMsg};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_tungstenite::tungstenite::Message;
use tunneld::config::Config;
use tunneld::registry::Registry;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

#[path = "common/tls.rs"]
mod tls;
use tls::provision_tls;

struct Harness {
    _dir: tempfile::TempDir,
    cfg: Config,
    served: tunneld::Served,
    ws_url: String,
    server_pub: Vec<u8>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.served.handle.abort();
    }
}

/// A daemon on loopback. `seam` sets `test_tunnel_address_base`, which is the
/// only configuration in which a loopback phone counts as the session's peer.
async fn harness(seam: bool) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let (tls_cert_path, tls_key_path) = provision_tls(dir.path());
    let pwa_dir = dir.path().join("pwa");
    std::fs::create_dir_all(&pwa_dir).unwrap();
    std::fs::write(dir.path().join("vapid.pem"), b"test-vapid-key-placeholder").unwrap();
    std::fs::write(dir.path().join("ca.pem"), b"placeholder").unwrap();
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        unix_socket: dir.path().join("cp.sock"),
        keys_path: dir.path().join("keys.json"),
        registry_path: dir.path().join("registry.json"),
        vapid_key_path: dir.path().join("vapid.pem"),
        ca_cert_path: dir.path().join("ca.pem"),
        ws_url_hint: "wss://127.0.0.1/ws".into(),
        http_listen: "127.0.0.1:0".into(),
        tls_cert_path,
        tls_key_path,
        https_listen: "127.0.0.1:0".into(),
        pwa_dir,
        card_socket: None,
        preview_socket: None,
        wg_helper_socket: None,
        admin_socket: None,
        preview_expiry_ms: None,
        test_tunnel_address_base: seam.then(|| "10.99.0".to_string()),
        cp_peer_check: Some(tunneld::config::PeerCheck::Off),
        replay_cap: 64,
        wg: tunneld::config::WgParams {
            server_pub: "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA==".into(),
            endpoint: "127.0.0.1:51820".into(),
            subnet_base: "10.7.0".into(),
            dns: None,
        },
    };
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let ws_url = format!("ws://{}/ws", served.addr);
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    Harness {
        _dir: dir,
        cfg,
        served,
        ws_url,
        server_pub,
    }
}

impl Harness {
    /// One line to the desk socket and its one-line answer.
    async fn admin(&self, request: serde_json::Value) -> serde_json::Value {
        let mut desk = tokio::net::UnixStream::connect(self.cfg.admin_socket_path())
            .await
            .unwrap();
        desk.write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut reply = String::new();
        BufReader::new(desk).read_line(&mut reply).await.unwrap();
        serde_json::from_str(&reply).unwrap()
    }

    async fn open(&self, ttl_ms: u64) -> String {
        let reply = self
            .admin(serde_json::json!({ "open_pairing": {
                "peer_ip": "10.7.0.5", "name": "iPad", "ttl_ms": ttl_ms
            }}))
            .await;
        reply["session"]
            .as_str()
            .unwrap_or_else(|| panic!("no session opened: {reply}"))
            .to_string()
    }

    async fn approve(&self, session: &str, code: &str) -> serde_json::Value {
        self.admin(serde_json::json!({ "approve_pairing": { "session": session, "code": code } }))
            .await
    }

    async fn until_pending(&self, want: bool) {
        let pairing = &self.served.app.pairing;
        wait_async("the pending request to settle", || async move {
            let pending = pairing.snapshot().map(|s| s.pending).unwrap_or(false);
            Ok((pending == want).then_some(()))
        })
        .await;
    }
}

/// A phone that has sent its `pair_request` and is waiting for the answer.
struct Phone {
    ws: Ws,
    session: Session,
}

/// Runs the phone's side of the code pairing up to and including message 3.
/// `forge` signs the proof of possession over an unrelated hash.
async fn submit(h: &Harness, keys: &Keys, code: &str, forge: bool) -> Phone {
    let (mut ws, _) = tokio_tungstenite::connect_async(&h.ws_url).await.unwrap();
    ws.send(Message::Text(
        serde_json::to_string(&Hello::PairRequest { v: PROTO_V }).unwrap(),
    ))
    .await
    .unwrap();
    let mut hs = Handshake::xx_initiator(&keys.noise_priv).unwrap();
    ws.send(Message::Binary(hs.write_payload(&[]).unwrap()))
        .await
        .unwrap();
    let m2 = next_binary(&mut ws).await.expect("no message 2");
    hs.read_payload(&m2).unwrap();
    assert_eq!(hs.remote_static().unwrap(), h.server_pub, "server key");
    let hash = if forge {
        vec![0u8; 32]
    } else {
        hs.handshake_hash()
    };
    let payload = PairRequestPayload {
        code: code.into(),
        sign_pub: keys.device_id(),
        pop: proto::identity::sign_pop(keys, &hash),
    };
    ws.send(Message::Binary(
        hs.write_payload(&serde_json::to_vec(&payload).unwrap())
            .unwrap(),
    ))
    .await
    .unwrap();
    Phone {
        ws,
        session: hs.into_session().unwrap(),
    }
}

async fn next_binary(ws: &mut Ws) -> Option<Vec<u8>> {
    loop {
        match ws.next().await? {
            Ok(Message::Binary(b)) => return Some(b),
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => continue,
        }
    }
}

impl Phone {
    /// The next thing the server says, or `None` when it hung up.
    async fn answer(&mut self) -> Option<ServerMsg> {
        let ct = tokio::time::timeout(WAIT, next_binary(&mut self.ws))
            .await
            .expect("the server neither answered nor hung up")?;
        Some(serde_json::from_slice(&self.session.decrypt(&ct).unwrap()).unwrap())
    }

    async fn send(&mut self, msg: &ClientMsg) {
        let ct = self
            .session
            .encrypt(&serde_json::to_vec(msg).unwrap())
            .unwrap();
        self.ws.send(Message::Binary(ct)).await.unwrap();
    }
}

fn control(kind: &str, body: serde_json::Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: now_ms(),
        kind: kind.into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

#[tokio::test]
async fn the_server_key_is_served_over_https_and_never_stored() {
    let h = harness(false).await;
    let http = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let resp = http
        .get(format!("https://{}/server-key", h.served.https_addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let body: serde_json::Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
    let hex = body["server_pub_hex"].as_str().unwrap();
    assert_eq!(hex.len(), 64);
    assert_eq!(hex, hex::encode(&h.server_pub));
}

/// The whole flow: open at the desk, submit from the phone, a wrong code and
/// then the right one, `Paired`, and the connection goes on as the device. The
/// approval arrives after the handshake budget has passed, which is the proof
/// that the wait is outside it.
#[tokio::test]
async fn a_phone_pairs_by_code_after_the_handshake_budget_has_passed() {
    // `serve` reads the handshake budget only from this variable, and no
    // config field overrides it. Setting it is process-wide, which is safe
    // only because nextest runs each test in a process of its own.
    std::env::set_var("TUNNELD_HANDSHAKE_TIMEOUT_MS", "300");
    let h = harness(true).await;
    let session = h.open(60_000).await;
    let keys = Keys::generate();
    let mut phone = submit(&h, &keys, "482913", false).await;
    h.until_pending(true).await;
    window_async(
        h.served.app.handshake_timeout * 2,
        "the operator takes longer than a handshake to type",
    )
    .await;

    let wrong = h.approve(&session, "000000").await;
    assert_eq!(wrong["refused"], "wrong_code", "{wrong}");
    assert_eq!(wrong["tries_left"], 2);

    let right = h.approve(&session, "482913").await;
    assert_eq!(right["paired"], keys.device_id(), "{right}");
    assert_eq!(right["address_noted"], true, "{right}");
    match phone.answer().await {
        Some(ServerMsg::Paired { device_id }) => assert_eq!(device_id, keys.device_id()),
        other => panic!("the phone was not told it paired: {other:?}"),
    }
    // Recorded under the session's name, with its address already on record.
    let reg = Registry::load_or_create(&h.cfg.registry_path).unwrap();
    let dev = reg.device(&keys.device_id()).unwrap();
    assert_eq!(dev.name, "iPad");
    assert!(dev.last_ip.is_some(), "paired before the address was noted");
    drop(reg);

    // The same connection is now the device's session.
    phone
        .send(&ClientMsg::SendFrame {
            frame: control("list_devices", serde_json::json!({})),
        })
        .await;
    loop {
        match phone.answer().await {
            Some(ServerMsg::Frame { frame }) if frame.kind == "device_list" => {
                let rows = frame.body.unwrap()["devices"].clone();
                assert_eq!(rows[0]["name"], "iPad");
                assert_eq!(rows[0]["this_one"], true);
                break;
            }
            Some(_) => continue,
            None => panic!("the paired connection closed"),
        }
    }

    // Used once, and a close after it reports the pairing.
    assert_eq!(h.approve(&session, "482913").await["refused"], "no_session");
    let closed = h
        .admin(serde_json::json!({ "close_pairing": { "session": session } }))
        .await;
    assert_eq!(closed["closed"], "already_paired", "{closed}");
    assert_eq!(closed["device_id"], keys.device_id());
}

#[tokio::test]
async fn a_request_with_no_session_open_is_told_no_session() {
    let h = harness(true).await;
    let mut phone = submit(&h, &Keys::generate(), "482913", false).await;
    match phone.answer().await {
        Some(ServerMsg::PairRefused { reason }) => assert_eq!(reason, PairRefusal::NoSession),
        other => panic!("expected no_session, got {other:?}"),
    }
}

/// Without the test seam, a loopback connection is a process on this host,
/// never the new device, however the session was opened.
#[tokio::test]
async fn a_host_process_is_refused_wrong_peer_on_a_real_configuration() {
    let h = harness(false).await;
    let _session = h.open(60_000).await;
    let mut phone = submit(&h, &Keys::generate(), "482913", false).await;
    match phone.answer().await {
        Some(ServerMsg::PairRefused { reason }) => assert_eq!(reason, PairRefusal::WrongPeer),
        other => panic!("expected wrong_peer, got {other:?}"),
    }
    assert_eq!(h.served.app.pairing.snapshot().unwrap().submissions, 0);
}

/// A proof over the wrong hash is refused before the session is touched: no
/// pending request, no submission spent, no word sent back.
#[tokio::test]
async fn a_forged_proof_of_possession_reaches_no_session() {
    let h = harness(true).await;
    let _session = h.open(60_000).await;
    let mut phone = submit(&h, &Keys::generate(), "482913", true).await;
    assert!(phone.answer().await.is_none(), "a forged pop was answered");
    let snap = h.served.app.pairing.snapshot().unwrap();
    assert_eq!(snap.submissions, 0);
    assert!(!snap.pending);
}

/// A phone that reloads drops its connection, and with it its request; the
/// same keys with a new code then go through.
#[tokio::test]
async fn a_closed_connection_withdraws_its_request() {
    let h = harness(true).await;
    let session = h.open(60_000).await;
    let keys = Keys::generate();
    let first = submit(&h, &keys, "111111", false).await;
    h.until_pending(true).await;
    drop(first);
    h.until_pending(false).await;

    let mut again = submit(&h, &keys, "482913", false).await;
    h.until_pending(true).await;
    assert_eq!(
        h.approve(&session, "482913").await["paired"],
        keys.device_id()
    );
    assert!(matches!(
        again.answer().await,
        Some(ServerMsg::Paired { .. })
    ));
}

/// A close from the desk ends the phone's wait with `expired`, and the desk is
/// told `cancelled`.
#[tokio::test]
async fn a_close_before_approval_cancels_and_tells_the_phone() {
    let h = harness(true).await;
    let session = h.open(60_000).await;
    let mut phone = submit(&h, &Keys::generate(), "482913", false).await;
    h.until_pending(true).await;
    let closed = h
        .admin(serde_json::json!({ "close_pairing": { "session": session } }))
        .await;
    assert_eq!(closed["closed"], "cancelled", "{closed}");
    match phone.answer().await {
        Some(ServerMsg::PairRefused { reason }) => assert_eq!(reason, PairRefusal::Expired),
        other => panic!("expected expired, got {other:?}"),
    }
    assert_eq!(h.approve(&session, "482913").await["refused"], "no_session");
}

/// The paste flow is untouched, including while a code session is open.
#[tokio::test]
async fn the_paste_token_pairing_still_works_beside_an_open_session() {
    let h = harness(true).await;
    let _session = h.open(60_000).await;
    let token = Registry::load_or_create(&h.cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let keys = Keys::generate();
    client_core::pair(&h.ws_url, &token, "pasted", &keys, &h.server_pub)
        .await
        .expect("token pairing broke");
    let reg = Registry::load_or_create(&h.cfg.registry_path).unwrap();
    assert_eq!(reg.device(&keys.device_id()).unwrap().name, "pasted");
    assert!(!h.served.app.pairing.snapshot().unwrap().pending);
}

/// The desk socket still takes the revoke line, and refuses what it cannot
/// read.
#[tokio::test]
async fn the_desk_socket_still_answers_revoked_and_refuses_garbage() {
    let h = harness(false).await;
    assert_eq!(
        h.admin(serde_json::json!({ "revoked": "nobody" })).await["ok"],
        true
    );
    let refused = h
        .admin(serde_json::json!({ "open_pairing": { "peer_ip": "10.7.0.5" } }))
        .await;
    assert_eq!(refused["ok"], false, "{refused}");
    let bad_peer = h
        .admin(serde_json::json!({ "open_pairing": {
            "peer_ip": "10.7.0.1", "name": "x", "ttl_ms": 1000
        }}))
        .await;
    assert_eq!(bad_peer["refused"], "bad_peer");
}

/// An address that could not be written is said so, not reported as a plain
/// `paired`. Every invented address is taken first, so noting one fails.
#[tokio::test]
async fn a_pairing_whose_address_was_not_noted_says_so() {
    let h = harness(true).await;
    {
        let mut reg = Registry::load_or_create(&h.cfg.registry_path).unwrap();
        for host in 2..=254u8 {
            let k = Keys::generate();
            reg.enroll("filler", &k.noise_pub, &k.device_id()).unwrap();
            reg.note_seen(
                &k.device_id(),
                format!("10.99.0.{host}").parse().unwrap(),
                now_ms(),
                "10.7.0",
            )
            .unwrap();
        }
    }
    let session = h.open(60_000).await;
    let keys = Keys::generate();
    let mut phone = submit(&h, &keys, "482913", false).await;
    h.until_pending(true).await;
    let answer = h.approve(&session, "482913").await;
    assert_eq!(answer["paired"], keys.device_id(), "{answer}");
    assert_eq!(answer["address_noted"], false, "{answer}");
    assert!(matches!(
        phone.answer().await,
        Some(ServerMsg::Paired { .. })
    ));
}

/// A phone that paired and never heard it asks again with the same keys and
/// is told `Paired` at once, rather than refused.
#[tokio::test]
async fn a_phone_that_missed_its_paired_is_told_on_asking_again() {
    let h = harness(true).await;
    let session = h.open(60_000).await;
    let keys = Keys::generate();
    let first = submit(&h, &keys, "482913", false).await;
    h.until_pending(true).await;
    assert_eq!(
        h.approve(&session, "482913").await["paired"],
        keys.device_id()
    );
    drop(first);
    let mut again = submit(&h, &keys, "123456", false).await;
    match again.answer().await {
        Some(ServerMsg::Paired { device_id }) => assert_eq!(device_id, keys.device_id()),
        other => panic!("the paired phone was refused: {other:?}"),
    }
    let mut stranger = submit(&h, &Keys::generate(), "123456", false).await;
    match stranger.answer().await {
        Some(ServerMsg::PairRefused { reason }) => assert_eq!(reason, PairRefusal::Expired),
        other => panic!("other keys were not refused: {other:?}"),
    }
}

/// A device taken out of the registry after it paired, while its session is
/// still open, is refused by the backstop rather than let back in.
#[tokio::test]
async fn a_revoked_device_cannot_return_through_the_backstop() {
    let h = harness(true).await;
    let session = h.open(60_000).await;
    let keys = Keys::generate();
    let first = submit(&h, &keys, "482913", false).await;
    h.until_pending(true).await;
    assert_eq!(
        h.approve(&session, "482913").await["paired"],
        keys.device_id()
    );
    drop(first);
    Registry::load_or_create(&h.cfg.registry_path)
        .unwrap()
        .remove(&keys.device_id())
        .unwrap();
    let mut again = submit(&h, &keys, "123456", false).await;
    match again.answer().await {
        Some(ServerMsg::PairRefused { reason }) => assert_eq!(reason, PairRefusal::Expired),
        other => panic!("a removed device came back: {other:?}"),
    }
    assert!(Registry::load_or_create(&h.cfg.registry_path)
        .unwrap()
        .device(&keys.device_id())
        .is_none());
}
