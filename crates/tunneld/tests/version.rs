//! The version handshake, from the wire rather than from the Rust client.
//!
//! Every hello here is a hand-written JSON string, not a `Hello` value. A test
//! that built the greeting out of the same type the server parses could never
//! send the one shape that matters most — the greeting of an app that predates
//! the version field entirely, which is the shape every enrolled phone is
//! sending right now.

use futures_util::{SinkExt, StreamExt};
use proto::frame::PROTO_V;
use proto::identity::Keys;
use proto::link::TunToCp;
use proto::noise::Handshake;
use proto::testing::WAIT;
use proto::wire::{ClientMsg, ServerMsg};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_tungstenite::tungstenite::Message;
use tunneld::config::Config;
use tunneld::registry::Registry;

/// How long silence has to last before an accepted handshake is believed. An
/// accepted resume answers nothing until the client speaks, so this is the
/// wait that says "no refusal is coming".
const SILENCE_WAIT: std::time::Duration = std::time::Duration::from_millis(750);

#[path = "common/tls.rs"]
mod tls;
use tls::provision_tls;

fn test_config(dir: &std::path::Path) -> Config {
    let (tls_cert_path, tls_key_path) = provision_tls(dir);
    let pwa_dir = dir.join("pwa");
    std::fs::create_dir_all(&pwa_dir).unwrap();
    std::fs::write(dir.join("vapid.pem"), b"test-vapid-key-placeholder").unwrap();
    std::fs::write(
        dir.join("ca.pem"),
        b"-----BEGIN CERTIFICATE-----\ndGVzdC1jYS1jZXJ0LXBsYWNlaG9sZGVy\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    Config {
        listen: "127.0.0.1:0".into(),
        unix_socket: dir.join("cp.sock"),
        keys_path: dir.join("keys.json"),
        registry_path: dir.join("registry.json"),
        vapid_key_path: dir.join("vapid.pem"),
        ca_cert_path: dir.join("ca.pem"),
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
        test_tunnel_address_base: None,
        cp_peer_check: Some(tunneld::config::PeerCheck::Off),
        replay_cap: 4096,
        wg: tunneld::config::WgParams {
            server_pub: "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA==".into(),
            endpoint: "127.0.0.1:51820".into(),
            subnet_base: "10.7.0".into(),
            dns: None,
        },
    }
}

/// What the server said back, after a handshake the client completed
/// correctly.
#[derive(Debug)]
enum Answer {
    Paired(String),
    Error(String),
    /// The server hung up without saying anything — the failure decision 2
    /// exists to prevent: a silent dead app instead of a message.
    Closed,
    /// The server said nothing and kept the connection. For a resume, this is
    /// what acceptance looks like.
    Silent,
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// `None` for a closed connection, `Some(None)` for silence within `wait`.
#[allow(clippy::option_option)]
async fn next_binary(ws: &mut Ws, wait: std::time::Duration) -> Option<Option<Vec<u8>>> {
    let next = async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Binary(b))) => return Some(b),
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return None,
                Some(Ok(_)) => continue,
            }
        }
    };
    match tokio::time::timeout(wait, next).await {
        Err(_) => Some(None),
        Ok(answer) => answer.map(Some),
    }
}

async fn read_answer(
    ws: &mut Ws,
    session: &mut proto::noise::Session,
    wait: std::time::Duration,
) -> Answer {
    match next_binary(ws, wait).await {
        None => Answer::Closed,
        Some(None) => Answer::Silent,
        Some(Some(ct)) => {
            let plain = session.decrypt(&ct).unwrap();
            match serde_json::from_slice::<ServerMsg>(&plain).unwrap() {
                ServerMsg::Paired { device_id } => Answer::Paired(device_id),
                ServerMsg::Error { message } => Answer::Error(message),
                other => panic!("unexpected answer: {other:?}"),
            }
        }
    }
}

/// The XX pairing handshake, driven from a chosen greeting. Everything after
/// the greeting is exactly what a correct client does — a real proof of
/// possession over the real post-msg2 hash — so anything the server refuses
/// here, it refused on the version alone.
async fn pair_saying(
    url: &str,
    hello: &str,
    token: &str,
    keys: &Keys,
    expected_server_pub: &[u8],
) -> (Ws, proto::noise::Session, Answer) {
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws.send(Message::Text(hello.into())).await.unwrap();
    let mut hs = Handshake::xx_initiator(&keys.noise_priv).unwrap();
    ws.send(Message::Binary(hs.write_payload(&[]).unwrap()))
        .await
        .unwrap();
    let m2 = next_binary(&mut ws, WAIT).await.flatten().expect("no msg2");
    hs.read_payload(&m2).unwrap();
    assert_eq!(
        hs.remote_static().unwrap(),
        expected_server_pub,
        "server key mismatch"
    );
    let payload = client_core::build_pair_payload(keys, token, "phone", &hs.handshake_hash());
    ws.send(Message::Binary(
        hs.write_payload(&serde_json::to_vec(&payload).unwrap())
            .unwrap(),
    ))
    .await
    .unwrap();
    let mut session = hs.into_session().unwrap();
    let answer = read_answer(&mut ws, &mut session, WAIT).await;
    (ws, session, answer)
}

/// The IK resume handshake, driven from a chosen greeting. Returns as soon as
/// the server has either refused or fallen silent, so the caller can prove
/// liveness its own way.
async fn resume_saying(
    url: &str,
    hello: &str,
    keys: &Keys,
    server_pub: &[u8],
) -> (Ws, proto::noise::Session, Answer) {
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws.send(Message::Text(hello.into())).await.unwrap();
    let mut hs = Handshake::ik_initiator(&keys.noise_priv, server_pub).unwrap();
    ws.send(Message::Binary(hs.write().unwrap())).await.unwrap();
    let m2 = next_binary(&mut ws, WAIT).await.flatten().expect("no msg2");
    hs.read(&m2).unwrap();
    let mut session = hs.into_session().unwrap();
    let answer = read_answer(&mut ws, &mut session, SILENCE_WAIT).await;
    (ws, session, answer)
}

/// Drives the IK resume handshake as far as msg1 and reports whether the
/// server answered it.
///
/// `false` means the connection was closed before msg2, which is the only
/// shape that makes the installed client back off: `Conn.resume` resolves —
/// and resets `backoffMs` to 500 ms — the instant it reads msg2, so a client
/// refused *after* msg2 retries twice a second forever. Its pre-msg2 close
/// path rejects, and the reject is what doubles the backoff.
async fn resume_gets_msg2(url: &str, hello: &str, keys: &Keys, server_pub: &[u8]) -> bool {
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws.send(Message::Text(hello.into())).await.unwrap();
    let mut hs = Handshake::ik_initiator(&keys.noise_priv, server_pub).unwrap();
    ws.send(Message::Binary(hs.write().unwrap())).await.unwrap();
    next_binary(&mut ws, WAIT).await.flatten().is_some()
}

fn refusal_for(client_v: u16) -> String {
    format!(
        "This app is out of date and the server will not talk to it. \
         Force-close it and open it again to get the current version. \
         server v{PROTO_V} · this app v{client_v}"
    )
}

fn issue_token(cfg: &Config) -> String {
    Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap()
}

/// The greeting every phone enrolled before this round sends: no version field
/// at all. It must be refused with the sentence, not silently accepted and not
/// silently dropped.
#[tokio::test]
async fn a_pairing_greeting_with_no_version_is_refused_with_the_message() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = issue_token(&cfg);
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let keys = Keys::generate();

    let (_ws, _s, answer) = pair_saying(&url, r#"{"op":"pair"}"#, &token, &keys, &server_pub).await;
    match &answer {
        Answer::Error(message) => assert_eq!(*message, refusal_for(1)),
        other => panic!("an app with no version was not refused: {other:?}"),
    }
    served.handle.abort();
}

/// The refusal is the end of the conversation. A client left holding an open
/// socket waits for a server that will never answer it.
#[tokio::test]
async fn a_refused_greeting_closes_the_connection() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = issue_token(&cfg);
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let keys = Keys::generate();

    let (mut ws, mut session, answer) =
        pair_saying(&url, r#"{"op":"pair"}"#, &token, &keys, &server_pub).await;
    assert!(
        matches!(answer, Answer::Error(_)),
        "expected the refusal first, got {answer:?}"
    );
    let after = read_answer(&mut ws, &mut session, WAIT).await;
    assert!(
        matches!(after, Answer::Closed),
        "the server kept the connection open after refusing it: {after:?}"
    );
    served.handle.abort();
}

/// A refused pairing must cost the operator nothing: the one-time token is
/// still redeemable and no device was enrolled. Proven by pairing again with
/// the same token from a current client, which cannot succeed if it was burned.
#[tokio::test]
async fn a_refused_pairing_does_not_burn_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = issue_token(&cfg);
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;

    let stale = Keys::generate();
    let (_ws, _s, answer) =
        pair_saying(&url, r#"{"op":"pair"}"#, &token, &stale, &server_pub).await;
    assert!(
        matches!(answer, Answer::Error(_)),
        "expected the stale app to be refused, got {answer:?}"
    );

    let raw = std::fs::read(&cfg.registry_path).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        v["devices"].as_array().map(|d| d.len()).unwrap_or(0),
        0,
        "a refused pairing enrolled a device"
    );

    let fresh = Keys::generate();
    client_core::pair(&url, &token, "phone", &fresh, &server_pub)
        .await
        .expect("the token was burned by a pairing the server refused");
    served.handle.abort();
}

/// A version older than the server's, stated explicitly, is refused with its
/// own number in the message. Both numbers, because "out of date" without them
/// is unfalsifiable from the operator's side.
#[tokio::test]
async fn an_older_stated_version_is_refused_and_named() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = issue_token(&cfg);
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let keys = Keys::generate();

    let (_ws, _s, answer) =
        pair_saying(&url, r#"{"op":"pair","v":1}"#, &token, &keys, &server_pub).await;
    match &answer {
        Answer::Error(message) => {
            assert_eq!(*message, refusal_for(1));
            assert!(
                message.contains(&format!("server v{PROTO_V}")),
                "the message must name the server's version: {message}"
            );
        }
        other => panic!("v1 was not refused: {other:?}"),
    }
    served.handle.abort();
}

/// Resume is gated too, and by the same sentence — an already-enrolled phone
/// is exactly the one that reaches this path.
#[tokio::test]
async fn a_resume_from_a_stale_app_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = issue_token(&cfg);
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let keys = Keys::generate();

    client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .expect("pairing at the current version must work");

    let (_ws, _s, answer) = resume_saying(&url, r#"{"op":"resume"}"#, &keys, &server_pub).await;
    match &answer {
        Answer::Error(message) => assert_eq!(*message, refusal_for(1)),
        other => panic!("a stale resume was not refused: {other:?}"),
    }
    served.handle.abort();
}

/// The first refusal carries the sentence; the one that comes straight back
/// after it does not get as far as being answered.
///
/// Without this, a stale phone completes a full IK handshake and a registry
/// read twice a second for as long as the operator leaves the app open,
/// because its backoff resets on msg2 and the refusal can only be sent after
/// msg2. Both halves are asserted here: silence the first refusal and decision
/// 2's message never reaches anyone, so the cheap close must be the *second*
/// answer and not the first.
#[tokio::test]
async fn a_refused_resume_that_comes_straight_back_is_closed_before_msg2() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = issue_token(&cfg);
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let keys = Keys::generate();

    client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .expect("pairing at the current version must work");

    let (_ws, _s, answer) = resume_saying(&url, r#"{"op":"resume"}"#, &keys, &server_pub).await;
    match &answer {
        Answer::Error(message) => assert_eq!(*message, refusal_for(1)),
        other => panic!("the first stale resume must carry the sentence: {other:?}"),
    }

    assert!(
        !resume_gets_msg2(&url, r#"{"op":"resume"}"#, &keys, &server_pub).await,
        "a device refused a moment ago was handshaken with again, so its backoff resets \
         and it retries at 500 ms forever"
    );

    served.handle.abort();
}

/// A refusal is not a penalty served. The device that gets the sentence and
/// then upgrades is answered on its very next attempt — the cool-off is read
/// only on the path that was going to refuse anyway, never on the path that
/// accepts.
#[tokio::test]
async fn a_device_that_upgrades_after_being_refused_is_served_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = issue_token(&cfg);
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let keys = Keys::generate();

    // Stand in for the control plane, so the upgraded session has somewhere to
    // send the request that proves it is genuinely live and not merely
    // un-refused.
    let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (cp_read, _cp_write) = cp.into_split();
    let mut cp_lines = BufReader::new(cp_read).lines();

    client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .expect("pairing at the current version must work");

    let (_ws, _s, answer) = resume_saying(&url, r#"{"op":"resume"}"#, &keys, &server_pub).await;
    assert!(
        matches!(answer, Answer::Error(_)),
        "expected the stale resume to be refused, got {answer:?}"
    );

    let hello = format!(r#"{{"op":"resume","v":{PROTO_V}}}"#);
    let (mut ws, mut session, answer) = resume_saying(&url, &hello, &keys, &server_pub).await;
    assert!(
        matches!(answer, Answer::Silent),
        "the upgraded app was made to serve a penalty for the refusal before it: {answer:?}"
    );

    ws.send(Message::Binary(
        session
            .encrypt(
                &serde_json::to_vec(&ClientMsg::Subscribe {
                    channel: "trace/m1".into(),
                    after_seq: 0,
                    tail: 3,
                })
                .unwrap(),
            )
            .unwrap(),
    ))
    .await
    .unwrap();
    let line = tokio::time::timeout(WAIT, cp_lines.next_line())
        .await
        .expect("the upgraded session never reached the control plane")
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            serde_json::from_str::<TunToCp>(&line).unwrap(),
            TunToCp::TailRequest { tail: 3, .. }
        ),
        "expected the upgraded session to forward its tail request: {line}"
    );
    served.handle.abort();
}

/// A peer the registry does not hold is never noted, whatever version it
/// states. That is what bounds the cool-off: enrolment costs a one-time token
/// from the operator, and a fresh keypair costs nothing, so a set anyone could
/// write to would be a way to spend the daemon's memory.
///
/// Both attempts are also closed before msg2 — which the unknown-key refusal
/// already did — so the cheap close is indistinguishable from the refusal that
/// was there before it, and tells an observer nothing new about who is
/// enrolled.
#[tokio::test]
async fn an_unenrolled_key_is_never_noted() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;

    for attempt in 1..=8 {
        let stranger = Keys::generate();
        assert!(
            !resume_gets_msg2(&url, r#"{"op":"resume"}"#, &stranger, &server_pub).await,
            "attempt {attempt} from an unenrolled key was answered"
        );
    }
    assert!(
        served.app.refusals.is_empty(),
        "unenrolled senders wrote {} entries into the cool-off, so it is bounded by \
         what a sender chooses to hold rather than by enrolment",
        served.app.refusals.len()
    );
    served.handle.abort();
}

/// The other half of the gate, and the half a check that refused everything
/// would still fail: a client at the current version pairs, resumes, and is
/// answered. Resume is proven live rather than merely un-refused — silence is
/// what an accepted resume looks like, so the session is made to speak.
#[tokio::test]
async fn a_current_client_pairs_and_is_served() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = issue_token(&cfg);
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let keys = Keys::generate();

    // Stand in for the control plane, so a resumed session has somewhere to
    // send the request that proves it is alive.
    let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (cp_read, _cp_write) = cp.into_split();
    let mut cp_lines = BufReader::new(cp_read).lines();

    let hello = format!(r#"{{"op":"pair","v":{PROTO_V}}}"#);
    let (_ws, _s, answer) = pair_saying(&url, &hello, &token, &keys, &server_pub).await;
    match &answer {
        Answer::Paired(device_id) => assert!(!device_id.is_empty(), "paired without a device id"),
        other => panic!("a current client was not paired: {other:?}"),
    }

    let hello = format!(r#"{{"op":"resume","v":{PROTO_V}}}"#);
    let (mut ws, mut session, answer) = resume_saying(&url, &hello, &keys, &server_pub).await;
    assert!(
        matches!(answer, Answer::Silent),
        "a current client was not served on resume: {answer:?}"
    );

    ws.send(Message::Binary(
        session
            .encrypt(
                &serde_json::to_vec(&ClientMsg::Subscribe {
                    channel: "trace/m1".into(),
                    after_seq: 0,
                    tail: 3,
                })
                .unwrap(),
            )
            .unwrap(),
    ))
    .await
    .unwrap();
    let line = tokio::time::timeout(WAIT, cp_lines.next_line())
        .await
        .expect("the resumed session never reached the control plane")
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            serde_json::from_str::<TunToCp>(&line).unwrap(),
            TunToCp::TailRequest { tail: 3, .. }
        ),
        "expected the resumed session to forward its tail request: {line}"
    );
    served.handle.abort();
}
