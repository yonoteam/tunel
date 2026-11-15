use proto::frame::{now_ms, Frame, PROTO_V};
use proto::identity::{signed_body, Keys};
use proto::link::{CpToTun, TunToCp};
use proto::testing::{wait_async, WAIT};
use proto::wire::{ClientMsg, Hello, ServerMsg};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tunneld::config::Config;
use tunneld::registry::Registry;

#[path = "common/tls.rs"]
mod tls;
use tls::provision_tls;

/// Test harness: a live `tunneld` on a loopback ephemeral port, backed by a
/// tempdir. Owns the served task and aborts it on drop so parallel tests
/// don't leak background listeners.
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

impl Harness {
    async fn issue_token(&self) -> String {
        Registry::load_or_create(&self.cfg.registry_path)
            .unwrap()
            .issue_token(60_000)
            .unwrap()
    }

    /// Reads the registry file itself to check whether `device_id` was ever
    /// enrolled, rather than asking the crate whose enrollment path is under
    /// test.
    fn registry_has_device(&self, device_id: &str) -> bool {
        let Ok(raw) = std::fs::read(&self.cfg.registry_path) else {
            return false;
        };
        let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        v["devices"]
            .as_array()
            .map(|devs| devs.iter().any(|d| d["device_id"] == device_id))
            .unwrap_or(false)
    }
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let (tls_cert_path, tls_key_path) = provision_tls(dir.path());
    let pwa_dir = dir.path().join("pwa");
    std::fs::create_dir_all(&pwa_dir).unwrap();
    std::fs::write(dir.path().join("vapid.pem"), b"test-vapid-key-placeholder").unwrap();
    std::fs::write(
        dir.path().join("ca.pem"),
        b"-----BEGIN CERTIFICATE-----\ndGVzdC1jYS1jZXJ0LXBsYWNlaG9sZGVy\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        unix_socket: dir.path().join("cp.sock"),
        keys_path: dir.path().join("keys.json"),
        registry_path: dir.path().join("registry.json"),
        vapid_key_path: dir.path().join("vapid.pem"),
        ca_cert_path: dir.path().join("ca.pem"),
        ws_url_hint: "wss://127.0.0.1/ws".into(),
        http_listen: "127.0.0.1:0".into(),
        tls_cert_path: tls_cert_path.clone(),
        tls_key_path: tls_key_path.clone(),
        https_listen: "127.0.0.1:0".into(),
        pwa_dir: pwa_dir.clone(),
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
    }
}

/// A ~20-line inline copy of `client_core::pair`'s handshake, except it
/// signs a proof-of-possession over a bogus hash (`[0u8; 32]`) instead of
/// the real post-msg2 handshake hash. Used to prove the server rejects a
/// forged PoP instead of trusting the client's word for it.
async fn pair_with_forged_pop(
    url: &str,
    token: &str,
    keys: &Keys,
    expected_server_pub: &[u8],
) -> anyhow::Result<()> {
    use futures_util::{SinkExt, StreamExt};
    use proto::noise::Handshake;
    use tokio_tungstenite::tungstenite::Message;

    let (mut ws, _) = tokio_tungstenite::connect_async(url).await?;
    ws.send(Message::Text(serde_json::to_string(&Hello::Pair {
        v: PROTO_V,
    })?))
    .await?;
    let mut hs = Handshake::xx_initiator(&keys.noise_priv)?;
    ws.send(Message::Binary(hs.write_payload(&[])?)).await?;
    let m2 = loop {
        match ws.next().await.ok_or_else(|| anyhow::anyhow!("closed"))?? {
            Message::Binary(b) => break b,
            _ => continue,
        }
    };
    hs.read_payload(&m2)?;
    let server_pub = hs
        .remote_static()
        .ok_or_else(|| anyhow::anyhow!("no server static"))?;
    anyhow::ensure!(server_pub == expected_server_pub, "server key mismatch");
    // Forge: PoP over an unrelated hash, not the real one this session bound to.
    let payload = client_core::build_pair_payload(keys, token, "forged", &[0u8; 32]);
    ws.send(Message::Binary(
        hs.write_payload(&serde_json::to_vec(&payload)?)?,
    ))
    .await?;
    let mut session = hs.into_session()?;
    match ws.next().await {
        Some(Ok(Message::Binary(ct))) => {
            match serde_json::from_slice::<ServerMsg>(&session.decrypt(&ct)?)? {
                ServerMsg::Paired { .. } => Ok(()),
                other => anyhow::bail!("unexpected response: {other:?}"),
            }
        }
        _ => anyhow::bail!("connection closed before Paired (forged PoP refused)"),
    }
}

fn trace(seq: u64) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "trace/m1".into(),
        model_id: Some("m1".into()),
        seq, // the (fake) control plane owns numbering
        ts: now_ms(),
        kind: "trace".into(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({ "n": seq })),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

async fn deliver(cp: &mut tokio::net::unix::OwnedWriteHalf, channel: &str, frame: Frame) {
    let line = serde_json::to_string(&CpToTun::Deliver {
        channel: channel.into(),
        frame,
    })
    .unwrap();
    cp.write_all(format!("{line}\n").as_bytes()).await.unwrap();
}

#[path = "common/frames.rs"]
mod frames;
use frames::recv_frame;

#[tokio::test]
async fn full_loop_replay_gap_stop_and_range() {
    let dir = tempfile::tempdir().unwrap();
    let (tls_cert_path, tls_key_path) = provision_tls(dir.path());
    let pwa_dir = dir.path().join("pwa");
    std::fs::create_dir_all(&pwa_dir).unwrap();
    std::fs::write(dir.path().join("vapid.pem"), b"test-vapid-key-placeholder").unwrap();
    std::fs::write(
        dir.path().join("ca.pem"),
        b"-----BEGIN CERTIFICATE-----\ndGVzdC1jYS1jZXJ0LXBsYWNlaG9sZGVy\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        unix_socket: dir.path().join("cp.sock"),
        keys_path: dir.path().join("keys.json"),
        registry_path: dir.path().join("registry.json"),
        vapid_key_path: dir.path().join("vapid.pem"),
        ca_cert_path: dir.path().join("ca.pem"),
        ws_url_hint: "wss://127.0.0.1/ws".into(),
        http_listen: "127.0.0.1:0".into(),
        tls_cert_path: tls_cert_path.clone(),
        tls_key_path: tls_key_path.clone(),
        https_listen: "127.0.0.1:0".into(),
        pwa_dir: pwa_dir.clone(),
        card_socket: None,
        preview_socket: None,
        wg_helper_socket: None,
        admin_socket: None,
        preview_expiry_ms: None,
        test_tunnel_address_base: None,
        cp_peer_check: Some(tunneld::config::PeerCheck::Off),
        replay_cap: 4, // small on purpose: exercise truncation
        wg: tunneld::config::WgParams {
            server_pub: "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA==".into(),
            endpoint: "127.0.0.1:51820".into(),
            subnet_base: "10.7.0".into(),
            dns: None,
        },
    };
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (cp_read, mut cp_write) = cp.into_split();
    let mut cp_lines = BufReader::new(cp_read).lines();

    let keys = Keys::generate();
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let mut client = client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .unwrap();
    client
        .send(&ClientMsg::Subscribe {
            channel: "trace/m1".into(),
            after_seq: 0,
            tail: 0,
        })
        .await
        .unwrap();
    for n in 1..=3 {
        deliver(&mut cp_write, "trace/m1", trace(n)).await;
    }
    for n in 1..=3 {
        match recv_frame(&mut client).await {
            ServerMsg::Frame { frame } => assert_eq!(frame.seq, n),
            other => panic!("unexpected {other:?}"),
        }
    }

    // drop the link; more traffic flows while "offline"
    drop(client);
    for n in 4..=9 {
        deliver(&mut cp_write, "trace/m1", trace(n)).await;
    }
    let hub = &served.app.hub;
    wait_async("frame 9 in the ring while offline", || async move {
        let newest = hub.lock().await.latest("trace/m1", "trace").map(|f| f.seq);
        Ok((newest == Some(9)).then_some(()))
    })
    .await;

    // resume: honest gap (4..=5 evicted, cap 4 holds 6..=9), then available frames
    let mut client = client_core::resume(&url, &keys, &server_pub).await.unwrap();
    client
        .send(&ClientMsg::Subscribe {
            channel: "trace/m1".into(),
            after_seq: 3,
            tail: 0,
        })
        .await
        .unwrap();
    match recv_frame(&mut client).await {
        ServerMsg::ReplayGap {
            missing_from,
            missing_to,
            ..
        } => {
            assert_eq!((missing_from, missing_to), (4, 5));
        }
        other => panic!("expected gap, got {other:?}"),
    }
    for n in 6..=9 {
        match recv_frame(&mut client).await {
            ServerMsg::Frame { frame } => assert_eq!(frame.seq, n),
            other => panic!("unexpected {other:?}"),
        }
    }

    // on-demand range fetch of the evicted gap
    client
        .send(&ClientMsg::RangeRequest {
            channel: "trace/m1".into(),
            from_seq: 4,
            to_seq: 5,
            from_part: 0,
        })
        .await
        .unwrap();
    let line = tokio::time::timeout(WAIT, cp_lines.next_line())
        .await
        .expect("range request not seen")
        .unwrap()
        .unwrap();
    let req: TunToCp = serde_json::from_str(&line).unwrap();
    match req {
        TunToCp::RangeRequest {
            device_id,
            channel,
            from_seq: 4,
            to_seq: 5,
            ..
        } => {
            let hist = CpToTun::History {
                device_id,
                channel,
                frames: vec![trace(4), trace(5)],
                ask: 0,
            };
            cp_write
                .write_all(format!("{}\n", serde_json::to_string(&hist).unwrap()).as_bytes())
                .await
                .unwrap();
        }
        other => panic!("unexpected {other:?}"),
    }
    match recv_frame(&mut client).await {
        ServerMsg::History { frames, .. } => {
            assert_eq!(frames.iter().map(|f| f.seq).collect::<Vec<_>>(), vec![4, 5]);
        }
        other => panic!("unexpected {other:?}"),
    }

    // signed stop: attributed at the cp in < 1 s
    let body = signed_body(
        &keys,
        // Stamped as the app stamps every command it signs; unstamped, the
        // boundary refuses it as stale and the control plane never sees it.
        &serde_json::json!({
            "action":"stop","model_id":"m1","nonce":"e2e",
            "issued_at": proto::frame::now_ms(),
        }),
    );
    let stop = Frame {
        channel: "control".into(),
        kind: "stop".into(),
        seq: 0,
        body: Some(body),
        ..trace(0)
    };
    let sent_at = std::time::Instant::now();
    client
        .send(&ClientMsg::SendFrame { frame: stop })
        .await
        .unwrap();
    let line = tokio::time::timeout(std::time::Duration::from_secs(1), cp_lines.next_line())
        .await
        .expect("stop not at cp within 1s")
        .unwrap()
        .unwrap();
    let inbound: TunToCp = serde_json::from_str(&line).unwrap();
    match inbound {
        TunToCp::Inbound { device_id, frame } => {
            assert_eq!(device_id, keys.device_id());
            assert_eq!(frame.kind, "stop");
            assert!(sent_at.elapsed() < std::time::Duration::from_secs(1));
        }
        other => panic!("unexpected {other:?}"),
    }
    served.handle.abort();
}

#[tokio::test]
async fn pair_succeeds_with_valid_pop_and_pinned_key() {
    let h = harness().await;
    let token = h.issue_token().await;
    let keys = Keys::generate();
    let client = client_core::pair(&h.ws_url, &token, "iphone", &keys, &h.server_pub)
        .await
        .expect("valid pairing must succeed");
    drop(client);
}

/// The whole opt-in round trip over a real session: a device asks for one
/// session's news, the daemon writes it where a later push will look for it,
/// and the device is told what actually landed.
///
/// The unit tests either side of this cover the frame the device sends and the
/// registry the daemon writes; nothing but this reaches the connection loop
/// that joins them, and a choice that never leaves the socket looks identical
/// on the phone to one that was stored.
#[tokio::test]
async fn a_notify_is_stored_and_the_device_is_told_what_landed() {
    let h = harness().await;
    let token = h.issue_token().await;
    let keys = Keys::generate();
    let mut client = client_core::pair(&h.ws_url, &token, "iphone", &keys, &h.server_pub)
        .await
        .unwrap();

    let notify_as = |model: &str, on: bool, claim: Option<&str>| {
        let mut body = serde_json::json!({ "model_id": model, "on": on });
        if let Some(id) = claim {
            body["device_id"] = serde_json::json!(id);
        }
        ClientMsg::SendFrame {
            frame: Frame {
                v: PROTO_V,
                channel: "control".into(),
                model_id: Some(model.into()),
                seq: 0,
                ts: now_ms(),
                kind: "notify".into(),
                content_type: "application/json".into(),
                body: Some(body),
                blob_ref: None,
                part: None,
                parts: None,
            },
        }
    };
    let notify = |model: &str, on: bool| notify_as(model, on, None);

    client.send(&notify("m1", true)).await.unwrap();
    match recv_frame(&mut client).await {
        ServerMsg::Frame { frame } => {
            assert_eq!(frame.kind, "notify_state");
            assert_eq!(
                frame.body.as_ref().unwrap()["models"],
                serde_json::json!(["m1"])
            );
        }
        other => panic!("unexpected {other:?}"),
    }

    // Read the file rather than asking the crate whose write is under test.
    let stored = |h: &Harness, device_id: &str| -> serde_json::Value {
        let raw = std::fs::read(&h.cfg.registry_path).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        v["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["device_id"] == device_id)
            .expect("device is enrolled")["notify_models"]
            .clone()
    };
    assert_eq!(stored(&h, &keys.device_id()), serde_json::json!(["m1"]));

    // A second enrolled phone, and the first one naming it in a frame nothing
    // signs. The opt-in is taken from the session, never from the body, which
    // is the whole of what makes this frame safe to leave unsigned: read the
    // body instead and one phone silences another's alerts over the wire.
    let victim_token = h.issue_token().await;
    let victim_keys = Keys::generate();
    let victim = client_core::pair(
        &h.ws_url,
        &victim_token,
        "victim",
        &victim_keys,
        &h.server_pub,
    )
    .await
    .unwrap();
    drop(victim);
    client
        .send(&notify_as("m9", true, Some(&victim_keys.device_id())))
        .await
        .unwrap();
    match recv_frame(&mut client).await {
        ServerMsg::Frame { frame } => assert_eq!(
            frame.body.as_ref().unwrap()["models"],
            serde_json::json!(["m1", "m9"]),
            "the claim in the body was believed"
        ),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(
        stored(&h, &victim_keys.device_id()),
        serde_json::json!([]),
        "one device wrote another's notification opt-ins"
    );
    client.send(&notify("m9", false)).await.unwrap();
    recv_frame(&mut client).await;

    // And the off switch reaches disk too, or a bell could be rung and never
    // silenced.
    client.send(&notify("m1", false)).await.unwrap();
    match recv_frame(&mut client).await {
        ServerMsg::Frame { frame } => {
            assert_eq!(
                frame.body.as_ref().unwrap()["models"],
                serde_json::json!([])
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(stored(&h, &keys.device_id()), serde_json::json!([]));
}

#[tokio::test]
async fn pair_aborts_on_wrong_pinned_key() {
    let h = harness().await;
    let token = h.issue_token().await;
    let keys = Keys::generate();
    let wrong = vec![0u8; 32];
    let err = client_core::pair(&h.ws_url, &token, "iphone", &keys, &wrong)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("server key mismatch"));
}

#[tokio::test]
async fn token_is_single_use() {
    let h = harness().await;
    let token = h.issue_token().await;
    let k1 = Keys::generate();
    client_core::pair(&h.ws_url, &token, "a", &k1, &h.server_pub)
        .await
        .unwrap();
    let k2 = Keys::generate();
    assert!(
        client_core::pair(&h.ws_url, &token, "b", &k2, &h.server_pub)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn forged_pop_is_rejected() {
    let h = harness().await;
    let token = h.issue_token().await;
    let keys = Keys::generate();
    let refused = pair_with_forged_pop(&h.ws_url, &token, &keys, &h.server_pub).await;
    assert!(refused.is_err(), "forged PoP must not enroll");
    assert!(!h.registry_has_device(&keys.device_id()));
}

/// A revoked device is hung up on, from either door.
///
/// **The two doors are separate mechanisms with one meeting point.** A phone's
/// signed `revoke_device` runs the whole order inside this daemon — peer,
/// identity, socket — and a desk `tunneld revoke` runs the first two in its own
/// process and then dials this daemon for the third, because a separate process
/// has no other way into a running daemon's memory. Both end at the same
/// broadcast, which is why both are asserted here rather than only the one an
/// app can reach.
///
/// **Both devices are real enrolments and the fixtures are never the same
/// one.** A revoke is defined by the requester and the target being different
/// devices, and a test with one device could not tell "closed the right
/// connection" from "closed the only one".
#[tokio::test]
async fn a_revoked_device_is_hung_up_on_from_the_phone_and_from_the_desk() {
    use std::os::unix::fs::PermissionsExt as _;

    let h = harness().await;
    let state_dir = h.cfg.unix_socket.parent().unwrap().to_path_buf();
    // The root helper, faked. It answers from the helper crate's own `Reply`
    // type rather than from a string literal that agrees with it by
    // inspection, so a change to what the helper says breaks this rather than
    // passing over it.
    let helper = FakeHelper::start(
        &state_dir.join("wg-helper.sock"),
        tunel_wg_helper::Reply::ok("fake-peer-key".to_string()),
    );

    let keys_a = Keys::generate();
    let token = h.issue_token().await;
    let mut a = client_core::pair(
        &h.ws_url,
        &token,
        "the phone in hand",
        &keys_a,
        &h.server_pub,
    )
    .await
    .unwrap();
    let keys_b = Keys::generate();
    let token = h.issue_token().await;
    let mut b = client_core::pair(&h.ws_url, &token, "the old phone", &keys_b, &h.server_pub)
        .await
        .unwrap();

    // Only a record whose tunnel address this server knows can be revoked from
    // a phone, and every connection here arrives from loopback, which
    // `note_seen` refuses on purpose. Written directly, through the same
    // setter a real connection over the tunnel would have used.
    //
    // **Both devices get one, and that is the point of doing it for A at
    // all.** With an address only on B, "the phone in hand is not revocable"
    // would be true because A has no address rather than because it is the
    // phone in hand, and the rule this asserts could be deleted without the
    // test noticing — measured: it was.
    {
        let mut reg = Registry::load_or_create(&h.cfg.registry_path).unwrap();
        for (keys, ip) in [(&keys_a, "10.7.0.4"), (&keys_b, "10.7.0.5")] {
            reg.note_seen(&keys.device_id(), ip.parse().unwrap(), now_ms(), "10.7.0")
                .unwrap();
        }
    }

    // The listing first: it is what draws the slider, so a wrong row here is a
    // control the operator never sees or one they see over the wrong device.
    a.send(&ClientMsg::SendFrame {
        frame: control("list_devices", serde_json::json!({})),
    })
    .await
    .unwrap();
    let list = expect_kind(&mut a, "device_list").await;
    let rows = list.body.as_ref().unwrap()["devices"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "both enrolments must be listed: {rows:?}");
    let row_a = row_for(rows, &keys_a.device_id());
    let row_b = row_for(rows, &keys_b.device_id());
    assert_eq!(row_a["this_one"], true, "the asking device must be marked");
    assert_eq!(
        row_a["revocable"], false,
        "the phone in hand is never offered a revoke, even holding a tunnel address"
    );
    assert_eq!(row_a["note"], serde_json::Value::Null);
    assert_eq!(row_b["this_one"], false);
    assert_eq!(
        row_b["revocable"], true,
        "a record with a tunnel address is revocable"
    );
    assert_eq!(row_b["note"], serde_json::Value::Null);
    assert_eq!(
        row_b["fingerprint"].as_str().unwrap(),
        &keys_b.device_id()[..16],
        "the fingerprint is what the operator compares by eye"
    );
    assert_eq!(row_b["name"], "the old phone");

    // The act.
    let body = signed_body(
        &keys_a,
        &serde_json::json!({
            "action": "revoke_device",
            "device_id": keys_b.device_id(),
            "nonce": "e2e-revoke",
            "issued_at": proto::frame::now_ms(),
        }),
    );
    a.send(&ClientMsg::SendFrame {
        frame: control("revoke_device", body),
    })
    .await
    .unwrap();

    // The socket the revoke was aimed at is hung up on, and told nothing.
    assert!(
        matches!(tokio::time::timeout(WAIT, b.recv()).await, Ok(Ok(None))),
        "the revoked device's connection stayed open"
    );

    let ack = expect_kind(&mut a, "revoke_ack").await;
    let ack_body = ack.body.as_ref().unwrap();
    assert_eq!(
        ack_body["ok"], true,
        "the revoke did not report success: {ack_body}"
    );
    assert_eq!(ack_body["nonce"], "e2e-revoke");
    assert_eq!(ack_body["device_id"], keys_b.device_id());
    assert_eq!(ack_body["reason"], serde_json::Value::Null);
    assert_eq!(
        helper.requests().len(),
        1,
        "the WireGuard peer step must have run exactly once"
    );

    // And it cannot come back: the identity is out of the registry, so the
    // handshake never completes.
    assert!(!h.registry_has_device(&keys_b.device_id()));
    assert!(
        client_core::resume(&h.ws_url, &keys_b, &h.server_pub)
            .await
            .is_err(),
        "a revoked device's keys still opened a session"
    );

    // The desk door. `0600` and owner-only, because the state directory around
    // it is group-traversable by `tunel-link` on purpose — a resident reaches
    // the updater's staging socket through it — so a group-readable socket
    // here would let a resident hang up every phone on the server.
    let admin = state_dir.join("admin.sock");
    assert_eq!(
        std::fs::metadata(&admin).unwrap().permissions().mode() & 0o777,
        0o600,
        "the desk socket must be owner-only"
    );
    let mut desk = tokio::net::UnixStream::connect(&admin).await.unwrap();
    desk.write_all(
        format!("{}\n", serde_json::json!({ "revoked": keys_a.device_id() })).as_bytes(),
    )
    .await
    .unwrap();
    desk.flush().await.unwrap();
    let mut reply = String::new();
    BufReader::new(desk).read_line(&mut reply).await.unwrap();
    let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(reply["ok"], true, "the desk was refused: {reply}");
    assert!(
        matches!(tokio::time::timeout(WAIT, a.recv()).await, Ok(Ok(None))),
        "a desk revoke left the device's connection open"
    );
}

/// A record with no tunnel address is listed with the desk instruction and no
/// slider — the shape the dead enrolment takes, and the one identity-only
/// removal this product does not offer from a phone.
#[tokio::test]
async fn a_record_with_no_tunnel_address_is_listed_for_the_desk() {
    let h = harness().await;
    let keys_a = Keys::generate();
    let token = h.issue_token().await;
    let mut a = client_core::pair(
        &h.ws_url,
        &token,
        "the phone in hand",
        &keys_a,
        &h.server_pub,
    )
    .await
    .unwrap();
    let keys_dead = Keys::generate();
    let token = h.issue_token().await;
    // Enrolled and then gone: its keys went with an old browser store, so it
    // will never connect, so it never acquires an address.
    drop(
        client_core::pair(&h.ws_url, &token, "august", &keys_dead, &h.server_pub)
            .await
            .unwrap(),
    );

    a.send(&ClientMsg::SendFrame {
        frame: control("list_devices", serde_json::json!({})),
    })
    .await
    .unwrap();
    let list = expect_kind(&mut a, "device_list").await;
    let rows = list.body.as_ref().unwrap()["devices"].as_array().unwrap();
    let dead = row_for(rows, &keys_dead.device_id());
    assert_eq!(dead["revocable"], false);
    assert_eq!(
        dead["note"].as_str().unwrap(),
        format!(
            "remove at the desk: tunneld revoke {}",
            &keys_dead.device_id()[..16]
        ),
        "the row must say what to do instead"
    );

    // And the refusal is real, not only a drawing decision: a device that
    // ignored the missing slider is refused before anything is touched.
    let body = signed_body(
        &keys_a,
        &serde_json::json!({
            "action": "revoke_device",
            "device_id": keys_dead.device_id(),
            "nonce": "e2e-dead",
            "issued_at": proto::frame::now_ms(),
        }),
    );
    a.send(&ClientMsg::SendFrame {
        frame: control("revoke_device", body),
    })
    .await
    .unwrap();
    let ack = expect_kind(&mut a, "revoke_ack").await;
    let ack_body = ack.body.as_ref().unwrap();
    assert_eq!(ack_body["ok"], false);
    assert_eq!(ack_body["reason"], "registry");
    assert!(
        h.registry_has_device(&keys_dead.device_id()),
        "a refused revoke must touch nothing"
    );
}

/// A `control` frame carrying `body`, the shape the app sends.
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

/// Reads until a frame of `kind` arrives, so an unrelated frame in flight
/// cannot make this look like a missing answer.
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

fn row_for<'a>(rows: &'a [serde_json::Value], device_id: &str) -> &'a serde_json::Value {
    rows.iter()
        .find(|r| r["device_id"] == device_id)
        .unwrap_or_else(|| panic!("no row for {device_id} in {rows:?}"))
}

/// A stand-in for the root WireGuard helper: a real unix socket speaking the
/// real one-line protocol, answering every connection the same way and keeping
/// what it was asked.
struct FakeHelper {
    seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl FakeHelper {
    fn start(path: &std::path::Path, reply: tunel_wg_helper::Reply) -> Self {
        use std::io::{BufRead as _, Write as _};
        let listener = std::os::unix::net::UnixListener::bind(path).expect("the fake helper binds");
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let line = serde_json::to_string(&reply).expect("the helper's reply serializes");
        let recorded = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let mut reader = std::io::BufReader::new(stream.try_clone().expect("clone"));
                let mut request = String::new();
                if reader.read_line(&mut request).is_err() {
                    continue;
                }
                recorded.lock().unwrap().push(request);
                let mut out = stream;
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            }
        });
        Self { seen }
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

/// The control plane learns which connection opened an app and when that
/// connection goes, so that it can stop an app nobody is looking at. Over a
/// real session, because the connection id is minted and read in the
/// connection loop that no unit test reaches.
#[tokio::test]
async fn an_open_app_names_its_connection_and_the_close_of_that_connection_is_told() {
    let h = harness().await;
    let token = h.issue_token().await;
    let keys = Keys::generate();
    let cp = tokio::net::UnixStream::connect(&h.cfg.unix_socket)
        .await
        .unwrap();
    let (cp_read, _cp_write) = cp.into_split();
    let mut cp_lines = BufReader::new(cp_read).lines();
    let mut client = client_core::pair(&h.ws_url, &token, "iphone", &keys, &h.server_pub)
        .await
        .unwrap();
    let body = signed_body(
        &keys,
        &serde_json::json!({
            "action":"open_app","model_id":"m1","path":"site",
            "screen":"0123456789abcdef0123456789abcdef","nonce":"e2e-open",
            "issued_at": now_ms(),
        }),
    );
    let open = Frame {
        channel: "control".into(),
        kind: "open_app".into(),
        seq: 0,
        body: Some(body),
        ..trace(0)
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
        TunToCp::OpenApp {
            device_id,
            conn,
            tunel_origin,
            ..
        } => {
            assert_eq!(device_id, keys.device_id());
            assert!(tunel_origin.starts_with("https://"), "{tunel_origin}");
            conn
        }
        other => panic!("unexpected {other:?}"),
    };
    drop(client);
    let line = tokio::time::timeout(WAIT, cp_lines.next_line())
        .await
        .expect("the control plane was never told the connection closed")
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<TunToCp>(&line).unwrap(),
        TunToCp::ConnectionGone { conn }
    );
}

/// A rename comes back as the listing with the new name, to the renaming
/// connection; another device reads the new name on its next listing. A body
/// naming the other device renames nobody but the sender.
#[tokio::test]
async fn a_rename_answers_with_the_new_listing_and_others_see_it_next_time() {
    let h = harness().await;
    let keys_a = Keys::generate();
    let token = h.issue_token().await;
    let mut a = client_core::pair(&h.ws_url, &token, "iphone", &keys_a, &h.server_pub)
        .await
        .unwrap();
    let keys_b = Keys::generate();
    let token = h.issue_token().await;
    let mut b = client_core::pair(&h.ws_url, &token, "iphone", &keys_b, &h.server_pub)
        .await
        .unwrap();

    a.send(&ClientMsg::SendFrame {
        frame: control(
            "rename_device",
            serde_json::json!({ "name": "  iPad  ", "device_id": keys_b.device_id() }),
        ),
    })
    .await
    .unwrap();
    let list = expect_kind(&mut a, "device_list").await;
    let rows = list.body.as_ref().unwrap()["devices"].as_array().unwrap();
    assert_eq!(row_for(rows, &keys_a.device_id())["name"], "iPad");
    assert_eq!(row_for(rows, &keys_a.device_id())["this_one"], true);
    assert_eq!(row_for(rows, &keys_b.device_id())["name"], "iphone");

    b.send(&ClientMsg::SendFrame {
        frame: control("list_devices", serde_json::json!({})),
    })
    .await
    .unwrap();
    let list = expect_kind(&mut b, "device_list").await;
    let rows = list.body.as_ref().unwrap()["devices"].as_array().unwrap();
    assert_eq!(row_for(rows, &keys_a.device_id())["name"], "iPad");

    // Refusals carry their word, and the name is left as it was.
    for (name, word) in [("   ", "blank"), (&"x".repeat(33)[..], "too_long")] {
        a.send(&ClientMsg::SendFrame {
            frame: control("rename_device", serde_json::json!({ "name": name })),
        })
        .await
        .unwrap();
        let refused = expect_kind(&mut a, "rename_refused").await;
        assert_eq!(refused.body.as_ref().unwrap()["reason"], word);
    }
    let reg = Registry::load_or_create(&h.cfg.registry_path).unwrap();
    assert_eq!(reg.device(&keys_a.device_id()).unwrap().name, "iPad");
}
