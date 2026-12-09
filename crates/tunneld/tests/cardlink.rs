//! Integration tests run `tunneld::serve` against a fake updater on `card.sock`. They
//! exercise publication, direct replies and reconnect behavior over the real socket.

use proto::identity::Keys;
use proto::testing::{wait_async, WAIT};
use proto::update::{
    DeployCard, DeployOutcome, DeployResult, TunToUpdater, UpdaterToTun, DEPLOY_CARD,
    DEPLOY_FINGERPRINT, DEPLOY_RESULT, UPDATE,
};
use proto::wire::{ClientMsg, ServerMsg};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixListener;
use tunneld::config::Config;
use tunneld::registry::Registry;

#[path = "common/tls.rs"]
mod tls;
use tls::provision_tls;

fn test_config(dir: &std::path::Path, card_socket: Option<std::path::PathBuf>) -> Config {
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
        card_socket,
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

async fn pair_device(cfg: &Config, name: &str, url: &str) -> (Keys, client_core::Client) {
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let keys = Keys::generate();
    let server_pub = proto::identity::Keys::load(&cfg.keys_path)
        .unwrap()
        .noise_pub;
    let client = client_core::pair(url, &token, name, &keys, &server_pub)
        .await
        .unwrap();
    (keys, client)
}

async fn recv_frame(client: &mut client_core::Client) -> ServerMsg {
    tokio::time::timeout(WAIT, client.recv())
        .await
        .expect("timed out waiting for a frame")
        .unwrap()
        .expect("connection closed")
}

/// The test binds `card.sock` because `tunneld::serve` only dials it, matching the
/// updater’s ownership of the production listener.
fn bind_card_socket(path: &std::path::Path) -> UnixListener {
    if path.exists() {
        std::fs::remove_file(path).unwrap();
    }
    UnixListener::bind(path).unwrap()
}

async fn write_updater_line(write_half: &mut OwnedWriteHalf, msg: &UpdaterToTun) {
    let mut line = serde_json::to_string(msg).unwrap();
    line.push('\n');
    write_half.write_all(line.as_bytes()).await.unwrap();
    write_half.flush().await.unwrap();
}

fn card(request_id: &str) -> DeployCard {
    DeployCard {
        request_id: request_id.to_string(),
        bundle_sha256: "a".repeat(64),
        short_hash: "aaaaaaaaaaaa".to_string(),
        serial: 1,
        targets: vec![],
        staged_at: 0,
        expires_at: 0,
        provenance: "test harness".to_string(),
        claimed_commit: None,
        claimed_summary: None,
        watchdog: false,
        previous_rollback_failed: false,
    }
}

fn result(request_id: &str, serial: u64) -> DeployResult {
    DeployResult {
        request_id: request_id.to_string(),
        serial,
        outcome: DeployOutcome::Installed,
        message: "installed".to_string(),
        candidate_build: None,
        reason: None,
        outstanding_rollback_failure: false,
    }
}

/// Read the hub directly to isolate publication from the subscription and replay paths
/// tested in `tests/serve.rs`.
async fn wait_for_update_frames(app: &tunneld::App, want: usize) -> Vec<proto::frame::Frame> {
    wait_async(
        &format!("{want} frame(s) on the update channel"),
        || async move {
            let frames = match app.hub.lock().await.replay(UPDATE, 0, 0) {
                proto::replay::Replay::Complete(frames) => frames,
                proto::replay::Replay::Truncated { available, .. } => available,
            };
            Ok((frames.len() >= want).then_some(frames))
        },
    )
    .await
}

async fn accept_updater(listener: &UnixListener) -> (OwnedReadHalf, OwnedWriteHalf) {
    let (stream, _addr) = tokio::time::timeout(WAIT, listener.accept())
        .await
        .expect("tunneld never dialled card.sock")
        .unwrap();
    stream.into_split()
}

/// Check both `UPDATE` and `DEPLOY_CARD`, since a frame delivered with the wrong channel or
/// kind cannot render as a deploy card.
///
/// Mutation: change `cardlink::publishable_frame`'s `channel` for a `Card` to
/// anything but `UPDATE`, or its `kind` to anything but `DEPLOY_CARD` — this
/// assertion fails either way, since it checks both fields explicitly rather
/// than only checking a frame arrived at all.
#[tokio::test]
async fn a_card_reaches_a_subscribed_device_on_the_update_channel() {
    let dir = tempfile::tempdir().unwrap();
    let card_socket = dir.path().join("card.sock");
    let listener = bind_card_socket(&card_socket);
    let cfg = test_config(dir.path(), Some(card_socket));
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let (_read, mut write) = accept_updater(&listener).await;
    write_updater_line(&mut write, &UpdaterToTun::Card(card("req-1"))).await;

    let frames = wait_for_update_frames(&served.app, 1).await;
    assert_eq!(frames.len(), 1, "the card never reached the update channel");

    let (_keys, mut client) = pair_device(&cfg, "phone", &url).await;
    client
        .send(&ClientMsg::Subscribe {
            channel: UPDATE.into(),
            after_seq: 0,
            tail: 0,
        })
        .await
        .unwrap();
    match recv_frame(&mut client).await {
        ServerMsg::Frame { frame } => {
            assert_eq!(
                frame.channel, UPDATE,
                "the card did not ride the update channel"
            );
            assert_eq!(frame.kind, DEPLOY_CARD, "the card's frame kind was wrong");
            assert_eq!(frame.body.unwrap()["request_id"], "req-1");
        }
        other => panic!("expected the card, got {other:?}"),
    }

    served.handle.abort();
}

fn deploy_command(kind: &str, body: serde_json::Value) -> ClientMsg {
    ClientMsg::SendFrame {
        frame: proto::frame::Frame {
            v: proto::frame::PROTO_V,
            channel: UPDATE.into(),
            model_id: None,
            seq: 0,
            ts: proto::frame::now_ms(),
            kind: kind.into(),
            content_type: "application/json".into(),
            body: Some(body),
            blob_ref: None,
            part: None,
            parts: None,
        },
    }
}

async fn subscribe_deploy(client: &mut client_core::Client) {
    client
        .send(&ClientMsg::Subscribe {
            channel: UPDATE.into(),
            after_seq: 0,
            tail: 0,
        })
        .await
        .unwrap();
}

async fn expect_deploy_kind(client: &mut client_core::Client, kind: &str) -> serde_json::Value {
    let ServerMsg::Frame { frame } = recv_frame(client).await else {
        panic!("expected a deploy frame");
    };
    assert_eq!(frame.channel, UPDATE);
    assert_eq!(frame.kind, kind);
    frame.body.unwrap()
}

#[tokio::test]
async fn a_second_device_declines_twice_then_reload_and_tunnel_restart_cannot_restore_the_stage() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let card_socket = dir.path().join("card.sock");
    let listener = bind_card_socket(&card_socket);
    let stage = UnixListener::bind(dir.path().join("stage.sock")).unwrap();
    let cfg = test_config(dir.path(), Some(card_socket));
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let (_read, mut write) = accept_updater(&listener).await;
    write_updater_line(&mut write, &UpdaterToTun::Card(card("req-1"))).await;
    wait_for_update_frames(&served.app, 1).await;
    let (_keys, mut first) = pair_device(&cfg, "first", &url).await;
    let (keys, mut second) = pair_device(&cfg, "second", &url).await;
    for client in [&mut first, &mut second] {
        subscribe_deploy(client).await;
        expect_deploy_kind(client, DEPLOY_CARD).await;
    }
    for (nonce, cleared) in [("first-decline", true), ("repeat-decline", false)] {
        second
            .send(&deploy_command(
                "deploy_decline",
                serde_json::json!({ "request_id": "req-1", "nonce": nonce }),
            ))
            .await
            .unwrap();
        let (stream, _) = tokio::time::timeout(WAIT, stage.accept())
            .await
            .unwrap()
            .unwrap();
        let (read, mut stage_write) = stream.into_split();
        let mut line = String::new();
        BufReader::new(read).read_line(&mut line).await.unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            serde_json::json!({ "verb": "cancel", "request_id": "req-1" })
        );
        stage_write
            .write_all(if cleared {
                b"{\"ok\":true,\"cleared\":true}\n"
            } else {
                b"{\"ok\":true,\"cleared\":false}\n"
            })
            .await
            .unwrap();
        let answer = expect_deploy_kind(&mut second, "deploy_decline_answer").await;
        assert_eq!(answer["nonce"], nonce);
        assert_eq!(answer["request_id"], "req-1");
        assert_eq!(
            answer["result"],
            if cleared { "cancelled" } else { "refused" }
        );
    }
    let mut withdrawn = result("req-1", 1);
    withdrawn.outcome = DeployOutcome::Withdrawn;
    write_updater_line(&mut write, &UpdaterToTun::Result(withdrawn)).await;
    for client in [&mut first, &mut second] {
        assert_eq!(
            expect_deploy_kind(client, DEPLOY_RESULT).await["outcome"],
            "withdrawn"
        );
    }
    drop(second);
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let mut reloaded = client_core::resume(&url, &keys, &server_pub).await.unwrap();
    subscribe_deploy(&mut reloaded).await;
    expect_deploy_kind(&mut reloaded, DEPLOY_CARD).await;
    assert_eq!(
        expect_deploy_kind(&mut reloaded, DEPLOY_RESULT).await["outcome"],
        "withdrawn"
    );
    drop(first);
    drop(reloaded);
    served.shutdown.trigger();
    served.handle.await.unwrap();
    drop(served.app);
    drop(write);
    let restarted = tunneld::serve(cfg.clone()).await.unwrap();
    let (_read, _write) = accept_updater(&listener).await;
    let mut phone = client_core::resume(&format!("ws://{}/ws", restarted.addr), &keys, &server_pub)
        .await
        .unwrap();
    subscribe_deploy(&mut phone).await;
    phone
        .send(&deploy_command(
            "deploy_decline",
            serde_json::json!({ "request_id": "req-1", "nonce": "after-restart" }),
        ))
        .await
        .unwrap();
    assert_eq!(
        expect_deploy_kind(&mut phone, "deploy_decline_answer").await["result"],
        "refused"
    );
    drop(phone);
    restarted.shutdown.trigger();
    restarted.handle.await.unwrap();
}

#[tokio::test]
async fn an_approval_from_another_device_is_forwarded_before_decline_is_refused() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.sock");
    let listener = bind_card_socket(&path);
    let stage = UnixListener::bind(dir.path().join("stage.sock")).unwrap();
    // If the tunnel mistakenly forwards the cancel after approval, an older
    // updater can answer success. The tunnel must refuse before this exchange.
    tokio::spawn(async move {
        let (socket, _) = stage.accept().await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut line = String::new();
        BufReader::new(read).read_line(&mut line).await.unwrap();
        write
            .write_all(b"{\"ok\":true,\"cleared\":true}\n")
            .await
            .unwrap();
    });
    let cfg = test_config(dir.path(), Some(path));
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let (read, mut write) = accept_updater(&listener).await;
    write_updater_line(&mut write, &UpdaterToTun::Card(card("req-1"))).await;
    wait_for_update_frames(&served.app, 1).await;
    let (keys, mut approver) = pair_device(&cfg, "approve", &url).await;
    let (_keys, mut decliner) = pair_device(&cfg, "decline", &url).await;
    let payload = serde_json::json!({ "action": "deploy", "request_id": "req-1", "bundle_sha256": "a".repeat(64),
        "serial": 1, "deploy_sig": "inner-sig", "nonce": "approve-once", "issued_at": proto::frame::now_ms() });
    approver
        .send(&deploy_command(
            "deploy_response",
            proto::identity::signed_body(&keys, &payload),
        ))
        .await
        .unwrap();
    let mut line = String::new();
    tokio::time::timeout(WAIT, BufReader::new(read).read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let forwarded: TunToUpdater = serde_json::from_str(&line).unwrap();
    assert!(
        matches!(forwarded, TunToUpdater::Response { device_id, payload: p } if device_id == keys.device_id() && p == payload)
    );
    decliner
        .send(&deploy_command(
            "deploy_decline",
            serde_json::json!({ "request_id": "req-1", "nonce": "decline-late" }),
        ))
        .await
        .unwrap();
    assert_eq!(
        expect_deploy_kind(&mut decliner, "deploy_decline_answer").await["result"],
        "refused"
    );
    drop(approver);
    drop(decliner);
    served.shutdown.trigger();
    served.handle.await.unwrap();
}

#[tokio::test]
async fn a_pending_decline_keeps_its_connection_responsive_through_shutdown() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.sock");
    let listener = bind_card_socket(&path);
    let stage = UnixListener::bind(dir.path().join("stage.sock")).unwrap();
    let cfg = test_config(dir.path(), Some(path));
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let (_read, mut write) = accept_updater(&listener).await;
    write_updater_line(&mut write, &UpdaterToTun::Card(card("req-1"))).await;
    wait_for_update_frames(&served.app, 1).await;
    let (_keys, mut client) = pair_device(&cfg, "phone", &format!("ws://{}/ws", served.addr)).await;
    subscribe_deploy(&mut client).await;
    expect_deploy_kind(&mut client, DEPLOY_CARD).await;
    client
        .send(&deploy_command(
            "deploy_decline",
            serde_json::json!({
                "request_id": "req-1", "nonce": "held-decline",
            }),
        ))
        .await
        .unwrap();
    let (socket, _) = tokio::time::timeout(WAIT, stage.accept())
        .await
        .unwrap()
        .unwrap();
    let mut held_stage = BufReader::new(socket);
    let mut request = String::new();
    held_stage.read_line(&mut request).await.unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&request).unwrap()["request_id"],
        "req-1"
    );

    client
        .send(&deploy_command("list_devices", serde_json::json!({})))
        .await
        .unwrap();
    assert!(matches!(recv_frame(&mut client).await,
        ServerMsg::Frame { frame } if frame.kind == proto::payload::DEVICE_LIST));
    let mut withdrawn = result("req-1", 1);
    withdrawn.outcome = DeployOutcome::Withdrawn;
    write_updater_line(&mut write, &UpdaterToTun::Result(withdrawn)).await;
    assert_eq!(
        expect_deploy_kind(&mut client, DEPLOY_RESULT).await["outcome"],
        "withdrawn"
    );
    // Keep the stage exchange unanswered until this same connection closes.
    served.shutdown.trigger();
    assert!(tokio::time::timeout(WAIT, client.recv())
        .await
        .unwrap()
        .unwrap()
        .is_none());
    tokio::time::timeout(WAIT, served.handle)
        .await
        .unwrap()
        .unwrap();
    let mut remaining = String::new();
    assert_eq!(
        tokio::time::timeout(WAIT, held_stage.read_line(&mut remaining))
            .await
            .unwrap()
            .unwrap(),
        0,
        "the closed connection drops its pending stage exchange"
    );
    drop(held_stage);
}

#[tokio::test]
async fn an_approval_waiting_for_cancel_keeps_its_connection_responsive_through_shutdown() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.sock");
    let listener = bind_card_socket(&path);
    let stage = UnixListener::bind(dir.path().join("stage.sock")).unwrap();
    let cfg = test_config(dir.path(), Some(path));
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let (read, mut write) = accept_updater(&listener).await;
    write_updater_line(&mut write, &UpdaterToTun::Card(card("req-1"))).await;
    wait_for_update_frames(&served.app, 1).await;
    let (keys, mut client) = pair_device(&cfg, "phone", &format!("ws://{}/ws", served.addr)).await;
    let app = served.app.clone();
    let cancel = tokio::spawn(async move { app.deploy_decisions.decline("req-1").await });
    let (socket, _) = tokio::time::timeout(WAIT, stage.accept())
        .await
        .unwrap()
        .unwrap();
    let mut held_stage = BufReader::new(socket);
    let mut request = String::new();
    held_stage.read_line(&mut request).await.unwrap();
    let payload = serde_json::json!({ "action": "deploy", "request_id": "req-1", "bundle_sha256": "a".repeat(64),
        "serial": 1, "deploy_sig": "inner-sig", "nonce": "held-approval", "issued_at": proto::frame::now_ms() });
    client
        .send(&deploy_command(
            "deploy_response",
            proto::identity::signed_body(&keys, &payload),
        ))
        .await
        .unwrap();
    client
        .send(&deploy_command("list_devices", serde_json::json!({})))
        .await
        .unwrap();
    assert!(matches!(recv_frame(&mut client).await,
        ServerMsg::Frame { frame } if frame.kind == proto::payload::DEVICE_LIST));
    let mut updater = BufReader::new(read);
    let mut line = String::new();
    assert!(matches!(
        futures_util::poll!(std::pin::pin!(updater.read_line(&mut line))),
        std::task::Poll::Pending
    ));
    served.shutdown.trigger();
    assert!(tokio::time::timeout(WAIT, client.recv())
        .await
        .unwrap()
        .unwrap()
        .is_none());
    tokio::time::timeout(WAIT, served.handle)
        .await
        .unwrap()
        .unwrap();
    held_stage
        .get_mut()
        .write_all(b"{\"ok\":true,\"cleared\":true}\n")
        .await
        .unwrap();
    assert!(cancel.await.unwrap());
}

#[tokio::test]
async fn one_connection_forwards_approval_before_a_following_decline() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.sock");
    let listener = bind_card_socket(&path);
    let stage = UnixListener::bind(dir.path().join("stage.sock")).unwrap();
    let cfg = test_config(dir.path(), Some(path));
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let (read, mut write) = accept_updater(&listener).await;
    write_updater_line(&mut write, &UpdaterToTun::Card(card("req-1"))).await;
    wait_for_update_frames(&served.app, 1).await;
    let (keys, mut client) = pair_device(&cfg, "phone", &format!("ws://{}/ws", served.addr)).await;
    let payload = serde_json::json!({ "action": "deploy", "request_id": "req-1", "bundle_sha256": "a".repeat(64),
        "serial": 1, "deploy_sig": "inner-sig", "nonce": "ordered-approval", "issued_at": proto::frame::now_ms() });
    client
        .send(&deploy_command(
            "deploy_response",
            proto::identity::signed_body(&keys, &payload),
        ))
        .await
        .unwrap();
    client
        .send(&deploy_command(
            "deploy_decline",
            serde_json::json!({ "request_id": "req-1", "nonce": "ordered-decline" }),
        ))
        .await
        .unwrap();
    let answer = tokio::select! {
        answer = expect_deploy_kind(&mut client, "deploy_decline_answer") => answer,
        _ = stage.accept() => panic!("approval-first must not send a cancellation"),
    };
    assert_eq!(answer["nonce"], "ordered-decline");
    assert_eq!(answer["result"], "refused");
    let mut line = String::new();
    tokio::time::timeout(WAIT, BufReader::new(read).read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(serde_json::from_str::<TunToUpdater>(&line).unwrap(), TunToUpdater::Response { payload: p, .. } if p == payload)
    );
    assert!(matches!(
        futures_util::poll!(std::pin::pin!(stage.accept())),
        std::task::Poll::Pending
    ));
    drop(client);
    served.shutdown.trigger();
    served.handle.await.unwrap();
}

/// Check delivery to the named device and absence on the other connection. Either assertion
/// alone would admit dropping or broadcasting the fingerprint. Neither device subscribes to
/// `update`: replacing `deliver_direct` with hub ingestion was measured to time out on the
/// named device. A broadcast to a subscribed other device would instead fail the absence
/// assertion.
#[tokio::test]
async fn a_fingerprint_reaches_only_the_named_device() {
    let dir = tempfile::tempdir().unwrap();
    let card_socket = dir.path().join("card.sock");
    let listener = bind_card_socket(&card_socket);
    let cfg = test_config(dir.path(), Some(card_socket));
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let (named_keys, mut named_client) = pair_device(&cfg, "named", &url).await;
    let (_other_keys, mut other_client) = pair_device(&cfg, "other", &url).await;
    // Direct delivery must work without a subscription, as it does for read answers.

    let (_read, mut write) = accept_updater(&listener).await;
    write_updater_line(
        &mut write,
        &UpdaterToTun::Fingerprint {
            device_id: named_keys.device_id(),
            fingerprint: "aa:bb:cc:dd".to_string(),
            nonce: "nonce-1".to_string(),
        },
    )
    .await;

    match recv_frame(&mut named_client).await {
        ServerMsg::Frame { frame } => {
            assert_eq!(frame.kind, DEPLOY_FINGERPRINT);
            assert_eq!(frame.body.as_ref().unwrap()["fingerprint"], "aa:bb:cc:dd");
            assert_eq!(frame.body.as_ref().unwrap()["nonce"], "nonce-1");
            assert_eq!(
                frame.seq, 0,
                "a direct answer must not claim a channel position"
            );
        }
        other => panic!("the named device got {other:?} instead of its fingerprint"),
    }

    let nothing = tokio::time::timeout(Duration::from_millis(300), other_client.recv()).await;
    assert!(
        nothing.is_err(),
        "a device the fingerprint never named received a frame anyway: {nothing:?}"
    );

    served.handle.abort();
}

/// The updater replays state on reconnect. An identical `Card` must not consume another
/// sequence number, and a new `Result` must use the next sequence. Removing the
/// `last_published` equality check was measured to produce three frames and advance the
/// result from sequence 2 to 3. The duplicate `Card` had `seq == 2`, and both
/// `assert_eq!(frames.len(), 2, ...)` and the result's `seq == 2` assertion failed.
#[tokio::test]
async fn a_replayed_card_is_not_republished_as_a_new_record() {
    let dir = tempfile::tempdir().unwrap();
    let card_socket = dir.path().join("card.sock");
    let listener = bind_card_socket(&card_socket);
    let cfg = test_config(dir.path(), Some(card_socket));
    let served = tunneld::serve(cfg.clone()).await.unwrap();

    let (_read1, mut write1) = accept_updater(&listener).await;
    let the_card = card("req-1");
    write_updater_line(&mut write1, &UpdaterToTun::Card(the_card.clone())).await;
    let first = wait_for_update_frames(&served.app, 1).await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].seq, 1);

    drop(write1);
    drop(_read1);

    // Replay the identical card before sending a new result, as the updater does on
    // reconnect.
    let (_read2, mut write2) = accept_updater(&listener).await;
    write_updater_line(&mut write2, &UpdaterToTun::Card(the_card)).await;
    write_updater_line(&mut write2, &UpdaterToTun::Result(result("req-1", 1))).await;

    let frames = wait_for_update_frames(&served.app, 2).await;
    assert_eq!(
        frames.len(),
        2,
        "the replayed card was republished as a new record: {frames:?}"
    );
    assert_eq!(frames[0].kind, DEPLOY_CARD);
    assert_eq!(frames[0].seq, 1);
    assert_eq!(frames[1].kind, DEPLOY_RESULT);
    assert_eq!(
        frames[1].seq, 2,
        "the result did not land at the very next sequence; something between minted an extra one"
    );

    served.handle.abort();
}

/// Without `card_socket`, drain `App::updater_tx` so a device handler cannot block on a
/// full channel. Send beyond its capacity to test draining rather than buffering. Removing
/// the `None => drain(app, rx).await` arm was measured to block past the test's timeout on
/// send 1025.
#[tokio::test]
async fn a_response_with_no_updater_configured_is_drained_not_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path(), None);
    let served = tunneld::serve(cfg).await.unwrap();

    let sent = tokio::time::timeout(WAIT, async {
        for i in 0..2000u32 {
            served
                .app
                .updater_tx
                .send(TunToUpdater::Response {
                    device_id: "phone-1".to_string(),
                    payload: serde_json::json!({ "n": i }),
                })
                .await
                .expect("updater_tx closed unexpectedly");
        }
    })
    .await;
    assert!(
        sent.is_ok(),
        "sending well past the channel's bound blocked; nothing is draining updater_tx"
    );

    served.handle.abort();
}

/// Without `card_socket`, answer a paired device’s `deploy_response` with `deploy_result`
/// so the app can distinguish a missing updater from a lost approval. Replacing the
/// `Response` refusal in `cardlink::drain` with a logged drop was measured to time out on
/// `recv_frame`.
#[tokio::test]
async fn a_response_with_no_updater_configured_is_answered_with_a_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path(), None);
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let (keys, mut client) = pair_device(&cfg, "phone", &url).await;

    served
        .app
        .updater_tx
        .send(TunToUpdater::Response {
            device_id: keys.device_id(),
            payload: serde_json::json!({ "request_id": "req-9", "serial": 3 }),
        })
        .await
        .unwrap();

    match recv_frame(&mut client).await {
        ServerMsg::Frame { frame } => {
            assert_eq!(frame.channel, UPDATE);
            assert_eq!(frame.kind, DEPLOY_RESULT);
            assert_eq!(
                frame.seq, 0,
                "an answer nothing stores must not claim a channel position"
            );
            let body = frame.body.unwrap();
            assert_eq!(body["outcome"], "refused");
            assert_eq!(body["request_id"], "req-9");
            assert_eq!(body["serial"], 3);
        }
        other => panic!("expected a deploy_result refusal, got {other:?}"),
    }

    served.handle.abort();
}

/// A connected updater that sends no replies must not prevent traffic from another device.
/// This covers updater silence before a decision, separately from disconnect and
/// parse failures. The held-decision tests above exercise the requesting connection
/// while its decline or approval waits for the stage gate.
///
/// The device pairs while the updater is silent, and that pairing is not bounded here:
/// it syncs the registry to disk for the token, its redemption and the enrolment. Beside
/// `scripts/run.sh --load` with six IO writers those writes were measured at up to 1.4s
/// for the token and 2.5s for the pairing, so a bound of `WAIT` on it failed in the full
/// gate on a daemon that was not stalled. A pairing that never finishes still fails: the
/// daemon's handshake timeout cuts it first (about 10s when the registry lock was held
/// across the updater connection), before the runner's slow-timeout would.
/// The bounded check is a `list_devices` round trip afterwards: it reads the registry
/// under the same lock pairing takes and writes nothing to disk, so it answers within
/// `WAIT` unless something is holding up the device's traffic.
#[tokio::test]
async fn an_updater_that_accepts_and_never_replies_does_not_block_other_traffic() {
    let dir = tempfile::tempdir().unwrap();
    let card_socket = dir.path().join("card.sock");
    let listener = bind_card_socket(&card_socket);
    let cfg = test_config(dir.path(), Some(card_socket));
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    // Keep both socket halves open to simulate an updater that is connected but
    // unresponsive.
    let (_read, _write) = accept_updater(&listener).await;

    let (_keys, mut client) = pair_device(&cfg, "phone", &url).await;
    let answered = tokio::time::timeout(WAIT, async {
        client
            .send(&ClientMsg::SendFrame {
                frame: proto::frame::Frame {
                    v: proto::frame::PROTO_V,
                    channel: "control".into(),
                    model_id: None,
                    seq: 0,
                    ts: proto::frame::now_ms(),
                    kind: "list_devices".into(),
                    content_type: "application/json".into(),
                    body: Some(serde_json::json!({})),
                    blob_ref: None,
                    part: None,
                    parts: None,
                },
            })
            .await
            .unwrap();
        client.recv().await
    })
    .await;
    match answered {
        Ok(Ok(Some(ServerMsg::Frame { frame }))) if frame.kind == proto::payload::DEVICE_LIST => {}
        Ok(other) => panic!("expected the device list, got {other:?}"),
        Err(_) => panic!(
            "ordinary traffic stalled behind an updater that accepted the connection and went silent"
        ),
    }

    served.handle.abort();
}

/// A missing `card_socket` listener must not block the executor during reconnect backoff.
/// On a single-threaded runtime, a blocking sleep after each immediately failed dial would
/// prevent all other tasks from running. Run the daemon on a separate thread so the
/// client’s `WAIT` timeout still runs under that mutation. When both ran on one runtime,
/// the blocking-backoff mutation also blocked the test's timeout and was caught only by
/// the runner's hang backstop minutes later. Bound a bare WebSocket upgrade
/// rather than pairing: under suite load, token issuance was measured up to 444ms, pairing
/// beyond 2s, and the upgrade below 6ms. Pairing performs registry file and directory
/// fsyncs plus key generation and a Noise handshake. It still runs afterward without this
/// bound. Replacing `tokio::time::sleep(backoff).await` with
/// `std::thread::sleep(backoff)` in `cardlink::dial_loop`'s connect-failure arm was measured
/// to fail at `WAIT` with this test's own message because the daemon's executor thread was
/// blocked instead of answering the WebSocket upgrade.
#[test]
fn card_sock_missing_at_startup_does_not_block_ordinary_traffic() {
    let dir = tempfile::tempdir().unwrap();
    let card_socket = dir.path().join("no-such-card.sock");
    let cfg = test_config(dir.path(), Some(card_socket));

    let (addr_tx, addr_rx) = std::sync::mpsc::channel();
    let daemon_cfg = cfg.clone();
    // Detach the daemon thread because the blocking-backoff mutation prevents it from
    // returning. The test process exit terminates it.
    std::thread::spawn(move || {
        let daemon_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        daemon_rt.block_on(async move {
            let served = tunneld::serve(daemon_cfg).await.unwrap();
            addr_tx.send(served.addr).unwrap();
            let _ = served.handle.await;
        });
    });
    // The call to `serve` returns bound listener addresses before spawned tasks run,
    // including a dial loop that could block the executor.
    let addr = addr_rx
        .recv()
        .expect("the daemon thread ended before serving");
    let url = format!("ws://{addr}/ws");

    let phone_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    // A WebSocket upgrade requires executor progress for accept and HTTP 101, without disk
    // I/O.
    let upgraded = phone_rt.block_on(async {
        tokio::time::timeout(WAIT, tokio_tungstenite::connect_async(url.clone())).await
    });
    match upgraded {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => panic!("the WebSocket upgrade was refused: {err}"),
        Err(_) => panic!(
            "the daemon never answered a WebSocket upgrade with card_socket \
             unreachable: its executor is not getting its thread back from \
             cardlink's dial loop"
        ),
    }

    // The upgrade already established executor progress. Pairing adds disk and crypto work,
    // so leave it outside the upgrade bound.
    phone_rt.block_on(pair_device(&cfg, "phone", &url));
}

/// The dial loop must reconnect on EOF or read error without returning from
/// `cardlink::run`. Returning was measured to resolve the enclosing `tokio::select!`,
/// ending WebSocket, HTTPS and control-plane serving. Pairing then failed with a reset
/// before the second accept could be tested.
#[tokio::test]
async fn the_updater_dying_mid_session_does_not_disrupt_ordinary_traffic() {
    let dir = tempfile::tempdir().unwrap();
    let card_socket = dir.path().join("card.sock");
    let listener = bind_card_socket(&card_socket);
    let cfg = test_config(dir.path(), Some(card_socket));
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let (read, write) = accept_updater(&listener).await;
    drop(read);
    drop(write);

    let (_keys, mut client) = pair_device(&cfg, "phone", &url).await;
    client
        .send(&ClientMsg::SetPushSubscription {
            subscription: String::new(),
        })
        .await
        .unwrap();

    let _second = accept_updater(&listener).await;

    served.handle.abort();
}

/// Malformed updater JSON must end the connection and trigger redial, matching the
/// updater’s handling of malformed client lines. Continuing after a parse error was
/// measured to time out on the second accept because the first connection remained open.
#[tokio::test]
async fn a_malformed_frame_from_the_updater_ends_the_connection_and_redials() {
    let dir = tempfile::tempdir().unwrap();
    let card_socket = dir.path().join("card.sock");
    let listener = bind_card_socket(&card_socket);
    let cfg = test_config(dir.path(), Some(card_socket));
    let served = tunneld::serve(cfg).await.unwrap();

    let (_read, mut write) = accept_updater(&listener).await;
    write.write_all(b"this is not json\n").await.unwrap();
    write.flush().await.unwrap();

    let _second = accept_updater(&listener).await;

    served.handle.abort();
}

/// The tunnel skips and logs unknown updater message types so a newer updater can
/// communicate with an older tunnel. Treating an unknown type as a parse error was
/// measured to discard the following card, causing `wait_for_update_frames` to fail.
#[tokio::test]
async fn an_unknown_updater_message_is_skipped_and_the_next_is_still_handled() {
    let dir = tempfile::tempdir().unwrap();
    let card_socket = dir.path().join("card.sock");
    let listener = bind_card_socket(&card_socket);
    let cfg = test_config(dir.path(), Some(card_socket));
    let served = tunneld::serve(cfg).await.unwrap();

    let (_read, mut write) = accept_updater(&listener).await;
    write
        .write_all(b"{\"op\":\"a_message_from_a_newer_updater\",\"request_id\":\"r\"}\n")
        .await
        .unwrap();
    write_updater_line(&mut write, &UpdaterToTun::Card(card("req-after-unknown"))).await;

    let frames = wait_for_update_frames(&served.app, 1).await;
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].kind, DEPLOY_CARD);
    assert_eq!(
        frames[0].body.as_ref().and_then(|b| b.get("request_id")),
        Some(&serde_json::json!("req-after-unknown"))
    );

    served.handle.abort();
}

/// Only unknown message types are skipped. Malformed fields in a known type must end the
/// connection and trigger redial. Skipping all parse errors was measured to time out on the
/// second accept because the first connection remained open.
#[tokio::test]
async fn a_malformed_line_of_a_known_type_still_ends_the_connection() {
    let dir = tempfile::tempdir().unwrap();
    let card_socket = dir.path().join("card.sock");
    let listener = bind_card_socket(&card_socket);
    let cfg = test_config(dir.path(), Some(card_socket));
    let served = tunneld::serve(cfg).await.unwrap();

    let (_read, mut write) = accept_updater(&listener).await;
    write
        .write_all(b"{\"op\":\"card\",\"request_id\":7}\n")
        .await
        .unwrap();
    write.flush().await.unwrap();

    let _second = accept_updater(&listener).await;

    served.handle.abort();
}
