//! These tests use literal JSON greetings to exercise wire compatibility, including
//! legacy greetings with no version field. Serializing `Hello` would always include its
//! current schema and miss that case.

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

/// An accepted resume sends no response until the client sends a request. Observe this
/// interval for unexpected refusal.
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

#[derive(Debug)]
enum Answer {
    Paired(String),
    Error(String),
    /// Closure without a message would leave the app disconnected without explaining the
    /// version refusal.
    Closed,
    /// An accepted resume keeps the socket open without an unsolicited response.
    Silent,
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Return `None` for closure and `Some(None)` for silence within `wait`.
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

/// The helper keeps the XX handshake and proof of possession valid after the supplied
/// greeting so refusal isolates version validation.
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

/// Complete IK with the supplied greeting and return its refusal or observed silence. The
/// caller must send a request to establish accepted-session progress.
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

/// Check closure before IK msg2. Receiving msg2 resolves `Conn.resume` and resets
/// `backoffMs` to 500 ms, so refusing afterward causes two retries per second. Closing
/// before msg2 rejects the resume and doubles backoff.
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

/// A legacy greeting without a version must receive the explanatory refusal rather than
/// silent acceptance or closure.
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

/// Close after refusal so the client does not wait for responses the server will never
/// send.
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

/// The daemon preserves the one-time token and enrols no device on version refusal.
/// Pair again with the same token from a current client to establish it remains
/// redeemable.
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

/// The daemon includes both client and server versions in refusal text so the
/// operator can verify which version is outdated.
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

/// The daemon applies the version gate to enrolled-device resume as well as pairing,
/// with the same explanatory refusal.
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

/// Send the explanatory refusal on the first stale resume, then close repeated attempts
/// before msg2. Otherwise msg2 resets client backoff, repeating IK and registry reads twice
/// a second. Check both responses so early closure cannot suppress the initial explanation.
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

/// The daemon applies cool-off only to refusals. A device that upgrades must be
/// accepted immediately despite its recorded stale-version attempt.
#[tokio::test]
async fn a_device_that_upgrades_after_being_refused_is_served_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = issue_token(&cfg);
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let keys = Keys::generate();

    // Provide a fake control-plane listener so a forwarded request establishes progress
    // after upgrade, beyond absence of refusal.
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

/// The daemon records only enrolled keys in the refusal cache. Arbitrary fresh key
/// pairs must not consume daemon memory. Unknown keys close before msg2 on every
/// attempt, preserving the existing observable refusal behavior.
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

/// Pair and resume a current client as a positive control against rejecting all versions.
/// Send a request after resume because silence alone cannot establish connection-loop
/// progress.
#[tokio::test]
async fn a_current_client_pairs_and_is_served() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = issue_token(&cfg);
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let keys = Keys::generate();

    // Provide a fake control-plane listener to observe a request from the resumed session.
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
