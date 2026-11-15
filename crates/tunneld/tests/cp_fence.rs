//! The `update`-channel fence, exercised end to end: a fake control plane
//! connects to the real `cp.sock` (the `serve.rs` pattern) and tries to put a
//! deploy-shaped frame on `update` directly, the way a resident that reached
//! this socket could. `handle_cp` in `cplink.rs` must refuse it before it
//! ever reaches the hub, regardless of whether the peer check
//! (`Config::cp_peer_check`) is configured — the fence and the peer check are
//! two different defenses, and this test turns the peer check off on purpose
//! to prove the fence does not depend on it. Off has to be said explicitly:
//! an absent `cp_peer_check` means the check is ON at `tunel-cp.service`, and
//! this fake control plane is a test thread whose cgroup names no such unit,
//! so the connection would be refused before the fence was ever reached.
//!
//! `cplink.rs`'s own unit tests cover `Deliver`, `History`, `Tail` and
//! `Direct` individually at the `handle_cp` level; this file is the one place
//! that proves the fence holds across the real socket rather than only
//! against a function call.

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

/// A `Config` with everything a test needs bound to ephemeral ports and a
/// temporary directory, matching `tests/serve.rs`'s own `test_config`.
/// `cp_peer_check` is turned off explicitly — see the module doc.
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

/// Property: a `Deliver` naming `update`, sent on the cp link exactly as a
/// forging resident could send it, never reaches a device subscribed to that
/// channel — while an ordinary `Deliver` sent right after, on the same
/// connection, does. The second half matters as much as the first: without
/// it, an implementation that dropped the connection outright (rather than
/// fencing one channel) would also pass.
///
/// Mutation: remove the channel guard from `handle_cp`'s `Deliver` arm in
/// `crates/tunneld/src/cplink.rs` — the forged frame then reaches the hub and
/// is broadcast to the subscribed device, and the first `recv_frame` below
/// observes it instead of the ordinary frame, failing the assertion.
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

    // What a resident that reached the forgeable cp link could send: a
    // deploy-card-shaped frame published directly, exactly the way
    // `tunel-cp`'s real `Deliver` messages are shaped (see
    // `crates/tunel-cp/src/daemon/outbox.rs`'s `publish`).
    let forged = serde_json::to_string(&CpToTun::Deliver {
        channel: UPDATE.to_string(),
        frame: frame_on(UPDATE, "deploy_card", "forged deploy card"),
    })
    .unwrap();
    cp_write
        .write_all(format!("{forged}\n").as_bytes())
        .await
        .unwrap();

    // A legitimate frame on an ordinary channel, sent on the same
    // connection right after: proof the fence is channel-specific, not a
    // side effect of the connection being dropped or stalled.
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

/// Property: a `Deliver` whose *outer* `channel` names an ordinary channel
/// but whose *frame* carries `channel: "update"` never reaches a device
/// subscribed to `update` — the exact forgery a fence that checks only the
/// outer field lets through, since `Hub::ingest` and the hub's broadcast key
/// off the frame's own channel field, never the outer one.
///
/// Mutation: revert `handle_cp`'s `Deliver` arm to checking only
/// `is_update_channel(&channel)`, the shape of the original bug — the frame
/// is then stored and broadcast under `update`, because that check only
/// looks at the outer field, `"trace/m1"`, and this test's first
/// `recv_frame` observes it on `update` instead of `trace/m1`, failing the
/// assertion. (Deleting only the equality check does not reproduce this on
/// its own, since `cplink.rs`'s current arm also checks
/// `is_update_channel(&frame.channel)` independently; see
/// `cplink.rs::tests::a_deliver_with_mismatched_channel_fields_is_refused_even_when_neither_is_update`
/// for the test that isolates the equality check by itself.)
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

    // The outer field names an ordinary channel; only the frame riding
    // inside claims `update`. This is what a forger who read only this
    // struct's outer field as the thing to fence would send.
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

/// The same mismatch, on `History`: the outer field names an ordinary
/// channel, the frame inside claims `update`. `History` answers a device
/// directly through `app.direct` rather than through the hub, so this
/// exercises a different code path than the `Deliver` test above — both must
/// hold independently.
///
/// Mutation: revert `handle_cp`'s `History` arm to checking only
/// `is_update_channel(&channel)` — the forged frame reaches the device as
/// `ServerMsg::History`, and the assertion below fails. (Deleting only the
/// equality check does not reproduce this on its own, since the current arm
/// also checks `frames.iter().any(is_update_channel)` independently; see
/// `cplink.rs::tests::a_history_reply_with_mismatched_channel_fields_is_refused_even_when_neither_is_update`
/// for the test that isolates the equality check by itself.)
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

    // A device is entered into `app.direct` on connect, not on subscribe —
    // `tests/serve.rs`'s `history_routes_to_current_connection_after_reconnect`
    // establishes the same thing, sending a `History` with no prior
    // `RangeRequest` at all.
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
        ServerMsg::History { channel, frames } => {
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

/// The same mismatch, on `Tail`: the outer field names an ordinary channel,
/// the frame inside claims `update`. `Tail`'s relay runs on its own spawned
/// task, so this also proves the mismatch check runs before that task is
/// ever spawned, not merely somewhere inside it.
///
/// Mutation: revert `handle_cp`'s `Tail` arm to checking only
/// `is_update_channel(&channel)` — the forged frame reaches the device as a
/// `ServerMsg::Frame` on `update`, and the assertion below fails. (Deleting
/// only the equality check does not reproduce this on its own; see
/// `cplink.rs::tests::a_tail_reply_with_mismatched_channel_fields_is_refused_even_when_neither_is_update`
/// for the test that isolates the equality check by itself.)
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
