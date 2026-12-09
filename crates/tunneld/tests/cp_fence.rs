//! Send forged `update` frames over a real `cp.sock` to check rejection before hub
//! ingestion. Explicitly disable `cp_peer_check` so this test isolates the channel fence.
//! An absent key enables `tunel-cp.service` checking and would reject the test process
//! before the fence. Unit tests in `cplink.rs` separately cover `Deliver`, `History`,
//! `Tail` and `Direct` at `handle_cp`.

use proto::frame::{Frame, PROTO_V};
use proto::identity::Keys;
use proto::link::CpToTun;
use proto::update::UPDATE;
use proto::wire::{ClientMsg, ServerMsg};
use tokio::io::AsyncWriteExt;
use tunneld::config::Config;
use tunneld::registry::Registry;

#[path = "common/tls.rs"]
mod tls;
use tls::provision_tls;

async fn recv_frame(client: &mut client_core::Client) -> ServerMsg {
    tokio::time::timeout(proto::testing::WAIT, client.recv())
        .await
        .expect("timed out")
        .unwrap()
        .expect("closed")
}

fn frame_on(channel: &str, kind: &str, text: &str) -> Frame {
    Frame {
        v: PROTO_V,
        channel: channel.to_string(),
        model_id: Some("m1".into()),
        seq: 0,
        ts: 0,
        kind: kind.to_string(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({ "text": text })),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// Disable the peer check to exercise channel validation from the test process’s cgroup.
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

/// Follow the forged `update` delivery with ordinary traffic on the same connection.
/// Otherwise dropping or stalling the entire connection could pass as channel rejection.
/// Removing the `Deliver` channel guard causes the first read to receive the forged frame.
#[tokio::test]
async fn a_forged_update_deliver_never_reaches_a_subscribed_device() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (_cp_read, mut cp_write) = cp.into_split();

    let keys = Keys::generate();
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let mut client = client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .unwrap();

    client
        .send(&ClientMsg::Subscribe {
            channel: UPDATE.to_string(),
            after_seq: 0,
            tail: 0,
        })
        .await
        .unwrap();
    client
        .send(&ClientMsg::Subscribe {
            channel: "trace/m1".to_string(),
            after_seq: 0,
            tail: 0,
        })
        .await
        .unwrap();

    // Use the `Deliver` shape emitted by `tunel-cp` publication to simulate a resident
    // forging an updater card on `cp.sock`.
    let forged = serde_json::to_string(&CpToTun::Deliver {
        channel: UPDATE.to_string(),
        frame: frame_on(UPDATE, "deploy_card", "forged deploy card"),
    })
    .unwrap();
    cp_write
        .write_all(format!("{forged}\n").as_bytes())
        .await
        .unwrap();

    // Ordinary traffic on the same connection proves the fence rejects a channel without
    // dropping or stalling the link.
    let legit = serde_json::to_string(&CpToTun::Deliver {
        channel: "trace/m1".to_string(),
        frame: frame_on("trace/m1", "trace", "ordinary trace record"),
    })
    .unwrap();
    cp_write
        .write_all(format!("{legit}\n").as_bytes())
        .await
        .unwrap();

    match recv_frame(&mut client).await {
        ServerMsg::Frame { frame } => {
            assert_eq!(
                frame.channel, "trace/m1",
                "a frame arrived on the update channel; the forged Deliver was not fenced: \
                 {frame:?}"
            );
        }
        other => panic!("unexpected {other:?}"),
    }

    served.handle.abort();
}

/// The hub routes by `frame.channel`, so checking only the outer `Deliver` channel permits
/// an `update` forgery. Replacing the guards with only the outer-channel check makes the
/// first read receive the forged frame. Removing equality validation alone does not
/// reproduce this because the inner channel is checked independently. The unit test
/// `a_deliver_with_mismatched_channel_fields_is_refused_even_when_neither_is_update`
/// isolates equality validation.
#[tokio::test]
async fn a_deliver_whose_frame_channel_disagrees_with_its_outer_channel_never_reaches_a_subscriber()
{
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (_cp_read, mut cp_write) = cp.into_split();

    let keys = Keys::generate();
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let mut client = client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .unwrap();

    client
        .send(&ClientMsg::Subscribe {
            channel: UPDATE.to_string(),
            after_seq: 0,
            tail: 0,
        })
        .await
        .unwrap();
    client
        .send(&ClientMsg::Subscribe {
            channel: "trace/m1".to_string(),
            after_seq: 0,
            tail: 0,
        })
        .await
        .unwrap();

    // The ordinary outer channel must not conceal the inner frame’s `update` channel.
    let forged = serde_json::to_string(&CpToTun::Deliver {
        channel: "trace/m1".to_string(),
        frame: frame_on(UPDATE, "deploy_card", "forged deploy card"),
    })
    .unwrap();
    cp_write
        .write_all(format!("{forged}\n").as_bytes())
        .await
        .unwrap();

    let legit = serde_json::to_string(&CpToTun::Deliver {
        channel: "trace/m1".to_string(),
        frame: frame_on("trace/m1", "trace", "ordinary trace record"),
    })
    .unwrap();
    cp_write
        .write_all(format!("{legit}\n").as_bytes())
        .await
        .unwrap();

    match recv_frame(&mut client).await {
        ServerMsg::Frame { frame } => {
            assert_eq!(
                frame.channel, "trace/m1",
                "a frame arrived on the update channel; the mismatched-field Deliver was not \
                 fenced: {frame:?}"
            );
        }
        other => panic!("unexpected {other:?}"),
    }

    served.handle.abort();
}

/// History replies use `app.direct` rather than the hub, so test their inner-channel guard
/// independently of `Deliver`. Checking only the outer channel delivers the forged
/// `ServerMsg::History`. Removing equality validation alone does not reproduce this because
/// the inner channels are also checked. The unit test
/// `a_history_reply_with_mismatched_channel_fields_is_refused_even_when_neither_is_update`
/// isolates equality validation.
#[tokio::test]
async fn a_history_reply_whose_frame_channel_disagrees_with_its_outer_channel_never_reaches_a_device(
) {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (_cp_read, mut cp_write) = cp.into_split();

    let keys = Keys::generate();
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let mut client = client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .unwrap();

    // Connection setup registers the device in `app.direct`. No subscription or
    // `RangeRequest` is needed, as also tested by
    // `history_routes_to_current_connection_after_reconnect`.
    let forged = serde_json::to_string(&CpToTun::History {
        device_id: keys.device_id(),
        channel: "trace/m1".to_string(),
        frames: vec![frame_on(UPDATE, "deploy_card", "forged deploy card")],
        ask: 0,
    })
    .unwrap();
    cp_write
        .write_all(format!("{forged}\n").as_bytes())
        .await
        .unwrap();

    let legit = serde_json::to_string(&CpToTun::History {
        device_id: keys.device_id(),
        channel: "trace/m1".to_string(),
        frames: vec![frame_on("trace/m1", "trace", "ordinary history record")],
        ask: 0,
    })
    .unwrap();
    cp_write
        .write_all(format!("{legit}\n").as_bytes())
        .await
        .unwrap();

    match recv_frame(&mut client).await {
        ServerMsg::History {
            channel, frames, ..
        } => {
            assert_eq!(channel, "trace/m1");
            assert_eq!(frames.len(), 1);
            assert_eq!(
                frames[0].channel, "trace/m1",
                "a frame carrying channel `update` reached the device inside a History reply"
            );
        }
        other => panic!("unexpected {other:?}"),
    }

    served.handle.abort();
}

/// Tail replies spawn a relay task. Reject mismatched channels before spawning it. Checking
/// only the outer channel delivers the forged `ServerMsg::Frame` on `update`. Removing
/// equality validation alone does not reproduce this. The unit test
/// `a_tail_reply_with_mismatched_channel_fields_is_refused_even_when_neither_is_update`
/// isolates equality validation.
#[tokio::test]
async fn a_tail_reply_whose_frame_channel_disagrees_with_its_outer_channel_never_reaches_a_device()
{
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let cp = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let (_cp_read, mut cp_write) = cp.into_split();

    let keys = Keys::generate();
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let mut client = client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .unwrap();

    let forged = serde_json::to_string(&CpToTun::Tail {
        device_id: keys.device_id(),
        channel: "trace/m1".to_string(),
        frames: vec![frame_on(UPDATE, "deploy_card", "forged deploy card")],
        missing_from: 0,
        missing_to: 0,
        ask: 0,
    })
    .unwrap();
    cp_write
        .write_all(format!("{forged}\n").as_bytes())
        .await
        .unwrap();

    let legit = serde_json::to_string(&CpToTun::Tail {
        device_id: keys.device_id(),
        channel: "trace/m1".to_string(),
        frames: vec![frame_on("trace/m1", "trace", "ordinary tail record")],
        missing_from: 0,
        missing_to: 0,
        ask: 0,
    })
    .unwrap();
    cp_write
        .write_all(format!("{legit}\n").as_bytes())
        .await
        .unwrap();

    match recv_frame(&mut client).await {
        ServerMsg::Frame { frame } => {
            assert_eq!(
                frame.channel, "trace/m1",
                "a frame carrying channel `update` reached the device inside a Tail reply: \
                 {frame:?}"
            );
        }
        other => panic!("unexpected {other:?}"),
    }

    served.handle.abort();
}
