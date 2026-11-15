//! The relay that gives an app its own origin: TLS on the tunnel host's public
//! port, bytes carried unchanged to the app's loopback port.
//!
//! Every port here comes from this file's own reserved range, never the
//! compiled `APP_PORTS`: `TEST_PORTS` is handed to the daemon through
//! `TUNEL_TEST_APP_PORTS`, and each test takes a port of its own so that tests
//! running in parallel processes never meet. The loopback ports (`+ 10000`)
//! stay below the kernel's ephemeral range.

use proto::app::{loopback_port, AppRefusal, TEST_ONLY_APP_PORTS_ENV};
use proto::frame::{now_ms, Frame, PROTO_V};
use proto::identity::{signed_body, Keys};
use proto::link::{CpToTun, TunToCp};
use proto::testing::{wait_async, WAIT};
use proto::wire::{ClientMsg, ServerMsg};
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tunneld::app_relay::AppRelays;
use tunneld::config::Config;
use tunneld::registry::Registry;

/// This file's ports. `TEST_LO..=TEST_HI` is the range in force; one past
/// either end is outside it.
const TEST_LO: u16 = 21600;
const TEST_HI: u16 = 21629;

fn reserve_test_ports() {
    std::env::set_var(TEST_ONLY_APP_PORTS_ENV, format!("{TEST_LO}-{TEST_HI}"));
}

struct Tls {
    ca_pem: String,
    cert_pem: String,
    key_pem: String,
}

fn tls() -> Tls {
    let ca = tunneld::provision::generate_ca("127.0.0.1").unwrap();
    let (cert_pem, key_pem) = tunneld::provision::generate_server_cert(&ca, "127.0.0.1").unwrap();
    Tls {
        ca_pem: ca.ca_cert_pem,
        cert_pem,
        key_pem,
    }
}

fn relays(tls: &Tls) -> AppRelays {
    reserve_test_ports();
    AppRelays::new(
        "127.0.0.1".parse().unwrap(),
        tls.cert_pem.as_bytes(),
        tls.key_pem.as_bytes(),
        "10.7.0",
    )
    .unwrap()
}

/// A TLS client that trusts only this test's CA and checks the name, so a
/// handshake that succeeds proves the relay presented the daemon's own cert.
async fn connect(
    tls: &Tls,
    port: u16,
    alpn: &[u8],
) -> Result<tokio_openssl::SslStream<TcpStream>, String> {
    use openssl::ssl::{SslConnector, SslMethod};
    let mut b = SslConnector::builder(SslMethod::tls_client()).unwrap();
    b.cert_store_mut()
        .add_cert(openssl::x509::X509::from_pem(tls.ca_pem.as_bytes()).unwrap())
        .unwrap();
    if !alpn.is_empty() {
        b.set_alpn_protos(alpn).unwrap();
    }
    let ssl = b
        .build()
        .configure()
        .unwrap()
        .into_ssl("127.0.0.1")
        .unwrap();
    let tcp = TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|e| format!("connect: {e}"))?;
    let mut stream = tokio_openssl::SslStream::new(ssl, tcp).unwrap();
    Pin::new(&mut stream)
        .connect()
        .await
        .map_err(|e| format!("handshake: {e}"))?;
    Ok(stream)
}

/// The app: one plain HTTP/1.1 listener on the loopback port, answering each
/// connection with `RESPONSE` and handing back the exact bytes it was sent.
const RESPONSE: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello";

async fn fake_app(public: u16) -> tokio::sync::mpsc::Receiver<Vec<u8>> {
    let listener = TcpListener::bind(("127.0.0.1", loopback_port(public)))
        .await
        .unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut got = Vec::new();
                let mut buf = [0u8; 1024];
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => got.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = s.write_all(RESPONSE).await;
                let _ = s.shutdown().await;
                let _ = tx.send(got).await;
            });
        }
    });
    rx
}

/// Sends one request through `stream` and reads the whole answer.
async fn exchange(mut stream: tokio_openssl::SslStream<TcpStream>, request: &[u8]) -> Vec<u8> {
    stream.write_all(request).await.unwrap();
    let mut out = Vec::new();
    tokio::time::timeout(WAIT, stream.read_to_end(&mut out))
        .await
        .expect("the answer never ended")
        .unwrap();
    out
}

fn request(port: u16) -> Vec<u8> {
    format!("GET /x?y=1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Odd:  kept  as-is\r\n\r\n")
        .into_bytes()
}

/// Waits until nothing accepts a TCP connection on `port`.
async fn wait_until_closed(port: u16) {
    wait_async(&format!("port {port} to stop accepting"), || async move {
        match TcpStream::connect(("127.0.0.1", port)).await {
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => Ok(Some(())),
            // A connection caught in the backlog of a listener being torn
            // down is reset: still closing, not yet closed.
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => Ok(None),
            Err(e) => Err(format!("unexpected connect error: {e}")),
            Ok(_) => Ok(None),
        }
    })
    .await
}

#[tokio::test]
async fn a_relay_carries_https_to_the_loopback_port() {
    let port = 21600;
    let tls = tls();
    let mut app = fake_app(port).await;
    let relays = relays(&tls);
    relays.ensure(port).await.unwrap();

    let stream = connect(&tls, port, b"").await.unwrap();
    let answer = exchange(stream, &request(port)).await;
    assert_eq!(answer, RESPONSE, "{}", String::from_utf8_lossy(&answer));
    let seen = tokio::time::timeout(WAIT, app.recv())
        .await
        .expect("the app saw no request")
        .unwrap();
    assert_eq!(seen, request(port), "the relay rewrote the request");
}

#[tokio::test]
async fn a_client_offering_h2_gets_http_1_1() {
    let port = 21601;
    let tls = tls();
    let mut app = fake_app(port).await;
    let relays = relays(&tls);
    relays.ensure(port).await.unwrap();

    let stream = connect(&tls, port, b"\x02h2\x08http/1.1").await.unwrap();
    assert_eq!(
        stream.ssl().selected_alpn_protocol(),
        Some(&b"http/1.1"[..]),
        "a browser offering h2 first must be held to HTTP/1.1"
    );
    // And it still works as HTTP/1.1, end to end.
    assert_eq!(exchange(stream, &request(port)).await, RESPONSE);
    assert!(app.recv().await.is_some());

    // A client offering only h2 negotiates nothing rather than h2.
    let only_h2 = connect(&tls, port, b"\x02h2").await.unwrap();
    assert_eq!(only_h2.ssl().selected_alpn_protocol(), None);
}

#[tokio::test]
async fn a_relay_refuses_a_port_outside_the_range() {
    let tls = tls();
    let relays = relays(&tls);
    for port in [TEST_LO - 1, TEST_HI + 1] {
        assert_eq!(
            relays.ensure(port).await,
            Err(AppRefusal::PortUnavailable),
            "port {port}"
        );
        // Nothing was bound there.
        assert!(
            TcpListener::bind(("127.0.0.1", port)).await.is_ok(),
            "port {port} was bound anyway"
        );
    }
}

#[tokio::test]
async fn ensure_twice_holds_one_listener() {
    let port = 21604;
    let tls = tls();
    let mut app = fake_app(port).await;
    let relays = relays(&tls);
    relays.ensure(port).await.unwrap();
    relays.ensure(port).await.unwrap();
    let stream = connect(&tls, port, b"").await.unwrap();
    assert_eq!(exchange(stream, &request(port)).await, RESPONSE);
    assert!(app.recv().await.is_some());

    // One release frees the port entirely: there was no second listener.
    relays.release(port);
    wait_until_closed(port).await;
    assert!(TcpListener::bind(("127.0.0.1", port)).await.is_ok());
}

#[tokio::test]
async fn release_closes_the_listener() {
    let port = 21605;
    let tls = tls();
    let _app = fake_app(port).await;
    let relays = relays(&tls);
    relays.ensure(port).await.unwrap();
    assert!(connect(&tls, port, b"").await.is_ok());
    relays.release(port);
    wait_until_closed(port).await;
    // And the same port can be relayed again straight after, as a restarted
    // app on the same port is.
    relays.ensure(port).await.unwrap();
    assert!(connect(&tls, port, b"").await.is_ok());
}

#[tokio::test]
async fn a_peer_outside_the_subnet_is_dropped() {
    let port = 21606;
    let tls = tls();
    let mut app = fake_app(port).await;
    let admit = Arc::new(AtomicBool::new(false));
    let seen = admit.clone();
    let relays = relays(&tls).with_peer_check(move |_: IpAddr| seen.load(Ordering::SeqCst));
    relays.ensure(port).await.unwrap();

    // Refused before TLS, so the handshake never completes and the app is
    // never dialled.
    let refused = connect(&tls, port, b"").await;
    assert!(refused.is_err(), "a refused peer completed a handshake");

    // The same listener admits a peer the check passes, so the refusal above
    // was the check and not a dead listener.
    admit.store(true, Ordering::SeqCst);
    let stream = connect(&tls, port, b"").await.unwrap();
    assert_eq!(exchange(stream, &request(port)).await, RESPONSE);
    assert_eq!(app.recv().await.unwrap(), request(port));
    assert!(
        app.try_recv().is_err(),
        "the refused peer reached the app as well"
    );
}

// ---- through the daemon: the control-plane link ----

struct Harness {
    _dir: tempfile::TempDir,
    cfg: Config,
    served: tunneld::Served,
    ws_url: String,
    server_pub: Vec<u8>,
    tls: Tls,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.served.handle.abort();
    }
}

async fn harness() -> Harness {
    reserve_test_ports();
    let dir = tempfile::tempdir().unwrap();
    let tls = tls();
    let tls_cert_path = dir.path().join("tls.crt");
    let tls_key_path = dir.path().join("tls.key");
    std::fs::write(&tls_cert_path, &tls.cert_pem).unwrap();
    std::fs::write(&tls_key_path, &tls.key_pem).unwrap();
    let pwa_dir = dir.path().join("pwa");
    std::fs::create_dir_all(&pwa_dir).unwrap();
    std::fs::write(dir.path().join("vapid.pem"), b"test-vapid-key-placeholder").unwrap();
    std::fs::write(dir.path().join("ca.pem"), tls.ca_pem.as_bytes()).unwrap();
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
        test_tunnel_address_base: None,
        cp_peer_check: Some(tunneld::config::PeerCheck::Off),
        replay_cap: 4096,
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
        tls,
    }
}

/// A paired phone that has asked to open an app, and the control plane's end
/// of the link with that open read off it.
struct Opened {
    client: client_core::Client,
    cp_lines: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    cp_write: tokio::net::unix::OwnedWriteHalf,
    device_id: String,
    conn: u64,
}

async fn open_app(h: &Harness) -> Opened {
    let token = Registry::load_or_create(&h.cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let keys = Keys::generate();
    let cp = tokio::net::UnixStream::connect(&h.cfg.unix_socket)
        .await
        .unwrap();
    let (cp_read, cp_write) = cp.into_split();
    let mut cp_lines = BufReader::new(cp_read).lines();
    let mut client = client_core::pair(&h.ws_url, &token, "iphone", &keys, &h.server_pub)
        .await
        .unwrap();
    let body = signed_body(
        &keys,
        &serde_json::json!({
            "action":"open_app","model_id":"m1","path":"site",
            "screen":"0123456789abcdef0123456789abcdef","nonce":"relay-open",
            "issued_at": now_ms(),
        }),
    );
    let open = Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: now_ms(),
        kind: "open_app".into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    };
    client
        .send(&ClientMsg::SendFrame { frame: open })
        .await
        .unwrap();
    let line = tokio::time::timeout(WAIT, cp_lines.next_line())
        .await
        .expect("the open never reached the control plane")
        .unwrap()
        .unwrap();
    let conn = match serde_json::from_str::<TunToCp>(&line).unwrap() {
        TunToCp::OpenApp { conn, .. } => conn,
        other => panic!("unexpected {other:?}"),
    };
    Opened {
        client,
        cp_lines,
        cp_write,
        device_id: keys.device_id(),
        conn,
    }
}

async fn send_cp(o: &mut Opened, msg: &CpToTun) {
    let line = serde_json::to_string(msg).unwrap();
    o.cp_write
        .write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();
}

fn app_ready(o: &Opened, port: u16) -> CpToTun {
    CpToTun::AppReady {
        device_id: o.device_id.clone(),
        conn: o.conn,
        nonce: Some("relay-open".into()),
        model_id: "m1".into(),
        path: "site".into(),
        name: "Notes".into(),
        port,
        started: true,
    }
}

async fn expect_kind(client: &mut client_core::Client, kind: &str) -> Frame {
    tokio::time::timeout(WAIT, async {
        loop {
            match client.recv().await.expect("the connection errored") {
                Some(ServerMsg::Frame { frame }) if frame.kind == kind => return frame,
                Some(_) => continue,
                None => panic!("the connection closed before a {kind} frame"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {kind} frame arrived"))
}

#[tokio::test]
async fn app_ready_from_cp_reaches_the_asking_connection_with_the_origin() {
    let port = 21607;
    let h = harness().await;
    let mut app = fake_app(port).await;
    let mut o = open_app(&h).await;

    let ready = app_ready(&o, port);
    send_cp(&mut o, &ready).await;
    let frame = expect_kind(&mut o.client, proto::payload::APP_READY).await;
    let body = frame.body.unwrap();
    assert_eq!(body["origin"], format!("https://127.0.0.1:{port}"));
    assert_eq!(body["nonce"], "relay-open");

    // The origin it was handed already answers: the listener is bound before
    // the phone is told where to go.
    let stream = connect(&h.tls, port, b"\x02h2\x08http/1.1").await.unwrap();
    assert_eq!(exchange(stream, &request(port)).await, RESPONSE);
    assert_eq!(app.recv().await.unwrap(), request(port));

    // And the app stopping closes it.
    send_cp(&mut o, &CpToTun::AppStopped { port }).await;
    wait_until_closed(port).await;
}

#[tokio::test]
async fn a_taken_port_is_port_unavailable_and_tells_cp() {
    let port = 21603;
    let h = harness().await;
    let _squatter = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let mut o = open_app(&h).await;

    let ready = app_ready(&o, port);
    send_cp(&mut o, &ready).await;
    let frame = expect_kind(&mut o.client, proto::payload::APP_REFUSED).await;
    let body = frame.body.unwrap();
    assert_eq!(body["reason"], "port-unavailable");
    assert_eq!(body["nonce"], "relay-open");

    let line = tokio::time::timeout(WAIT, o.cp_lines.next_line())
        .await
        .expect("the control plane was never told the relay failed")
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<TunToCp>(&line).unwrap(),
        TunToCp::AppRelayFailed {
            port,
            reason: AppRefusal::PortUnavailable
        }
    );
}

// ---- what an admitted peer cannot hold ----

/// Reads until the relay ends the connection: EOF or an error, never data.
async fn ends(mut tcp: impl tokio::io::AsyncRead + Unpin, what: &str) {
    let mut buf = [0u8; 64];
    match tokio::time::timeout(WAIT, tcp.read(&mut buf)).await {
        Ok(Ok(0)) | Ok(Err(_)) => {}
        Ok(Ok(n)) => panic!("{what}: read {n} bytes instead of an end"),
        Err(_) => panic!("{what}: the relay never ended the connection"),
    }
}

/// A peer that connects and never sends a ClientHello is dropped once the
/// handshake window passes, rather than holding a descriptor for ever.
#[tokio::test]
async fn a_peer_that_never_says_hello_is_dropped_after_the_handshake_window() {
    let port = 21608;
    let tls = tls();
    let mut app = fake_app(port).await;
    let relays = relays(&tls).with_limits(std::time::Duration::from_millis(200), 64);
    relays.ensure(port).await.unwrap();

    let silent = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    ends(silent, "a silent peer").await;

    // The listener is still serving everyone else.
    let stream = connect(&tls, port, b"").await.unwrap();
    assert_eq!(exchange(stream, &request(port)).await, RESPONSE);
    assert_eq!(app.recv().await.unwrap(), request(port));
}

/// Past the per-port ceiling a new connection is dropped, and the ones already
/// open keep working; once they close, a new one is admitted again.
#[tokio::test]
async fn a_connection_above_the_cap_is_dropped_and_the_others_keep_working() {
    let port = 21609;
    let tls = tls();
    let mut app = fake_app(port).await;
    let relays = relays(&tls).with_limits(std::time::Duration::from_secs(10), 2);
    relays.ensure(port).await.unwrap();

    let first = connect(&tls, port, b"").await.unwrap();
    let second = connect(&tls, port, b"").await.unwrap();
    assert!(
        connect(&tls, port, b"").await.is_err(),
        "a third connection was admitted over a ceiling of two"
    );

    assert_eq!(exchange(first, &request(port)).await, RESPONSE);
    assert_eq!(exchange(second, &request(port)).await, RESPONSE);
    assert_eq!(app.recv().await.unwrap(), request(port));
    assert_eq!(app.recv().await.unwrap(), request(port));

    // The two have closed, so the ceiling has room again.
    let tls = &tls;
    let again = wait_async(
        "a connection to be admitted after the others closed",
        || async move { Ok(connect(tls, port, b"").await.ok()) },
    )
    .await;
    assert_eq!(exchange(again, &request(port)).await, RESPONSE);
}

/// An app that stops takes its open connections with it: one held open
/// across the release reads its end.
#[tokio::test]
async fn an_open_relayed_connection_ends_on_release() {
    let port = 21610;
    let tls = tls();
    let _app = fake_app(port).await;
    let relays = relays(&tls);
    relays.ensure(port).await.unwrap();
    let open = connect(&tls, port, b"").await.unwrap();
    relays.release(port);
    ends(open, "a connection open across the release").await;
}
