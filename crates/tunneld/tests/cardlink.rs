//! Integration tests for `crates/tunneld/src/cardlink.rs`, driven against a
//! real `tunneld` (`tunneld::serve`) and a fake `card.sock` peer standing in
//! for `tunel-updated`'s `card.sock` server (`crates/tunel-updated/src/
//! card.rs`) — the same "real daemon, fake peer on the socket" pattern
//! `tests/serve.rs` already uses for the control-plane link. Each test's doc
//! comment states the property it holds and the mutation that would break
//! it.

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

// -------------------------------------------------------------- fixtures

#[path = "common/tls.rs"]
mod tls;
use tls::provision_tls;

/// A `Config` with everything a test needs bound to ephemeral ports and a
/// temporary directory, matching `tests/serve.rs`'s own `test_config`.
/// `card_socket` is the one field callers vary.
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

/// Pairs a fresh device against a running `tunneld`, issuing its own
/// one-time token from the registry file `served` was started with.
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

/// Binds the fake updater's end of `card.sock`, removing a stale file first —
/// `tunneld::serve` itself never creates this path, only dials it, so the
/// test owns the bind exactly as `tunel_updated::card`'s real server would.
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

/// The hub's own `update`-channel log once it holds `want` frames. Reading
/// the hub directly (rather than a device's own subscribe reply) isolates the
/// property under test — cardlink's publish behaviour — from the unrelated
/// subscribe/replay path `tests/serve.rs` already covers on its own.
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

// ------------------------------------------------------------------ tests

/// Property: a `Card` the updater sends reaches a device subscribed to the
/// `update` channel as a `Frame` with `channel == "update"` and
/// `type == "deploy_card"` — the shape the task brief's own "failing state"
/// pins.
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

/// Property: a `Fingerprint` reaches only the device it names — mirrors
/// `cplink.rs`'s own `a_direct_frame_reaches_the_device_it_names_and_no_other`,
/// applied to `cardlink`'s use of the same `deliver_direct` path. Both halves
/// matter for the reason that test's doc comment gives: an arm that sends
/// nothing satisfies "the other device heard nothing" and an arm that
/// broadcasts satisfies "the named device heard it" — only the pair proves
/// the frame went where it was addressed and nowhere else.
///
/// Mutation (named in the task brief): publish the fingerprint on `update`
/// through the hub instead of routing it through `app.direct` — the leak
/// `Direct` exists to prevent. Run by hand: swapping
/// `cardlink::handle_updater_msg`'s `Fingerprint` arm to call
/// `app.hub.lock().await.ingest(frame)` instead of `deliver_direct` makes
/// this test fail — not by leaking to the other device (neither device here
/// subscribes to `update`, so a hub broadcast reaches nobody), but by making
/// the *named* device's own read time out, since nothing stored or
/// broadcast-delivered ever reaches a session that never subscribed.
/// Either way the frame did not arrive exactly where it was addressed, which
/// is the property this test holds; a broadcast that happened to reach a
/// subscribed "other" device would fail the second assertion instead.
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
    // Neither device subscribes to anything: `deliver_direct` does not gate
    // on subscription state, matching `cplink.rs`'s own read-answer path.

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

    // The other device must see nothing at all within a bounded wait — not
    // even the fingerprint's own frame under a different guise.
    let nothing = tokio::time::timeout(Duration::from_millis(300), other_client.recv()).await;
    assert!(
        nothing.is_err(),
        "a device the fingerprint never named received a frame anyway: {nothing:?}"
    );

    served.handle.abort();
}

/// Property: `card.sock`'s replay of state this process already published
/// (see that module's own doc, "on every fresh connection... state is
/// replayed first") does not mint a second, wasted sequence number on the
/// `update` channel. A reconnect that replays an identical `Card` must leave
/// the channel exactly as it was; a genuinely new `Result` published right
/// after must land at the very next sequence, not two past it.
///
/// Mutation: delete the `last_published` equality check in
/// `cardlink::handle_updater_msg` (always publish). Run by hand: the channel
/// then holds 3 frames instead of 2 (the duplicate `Card` lands a second
/// time with `seq == 2`), and the `Result` that should be `seq == 2` becomes
/// `seq == 3` — this test's `assert_eq!(frames.len(), 2, ...)` and the
/// `seq == 2` assertion below both fail.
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

    // Force a redial: drop the updater's end of the connection.
    drop(write1);
    drop(_read1);

    // A fresh connection replays the SAME card first (exactly what
    // `card.sock`'s own module doc says a reconnect gets), then a genuinely
    // new `Result`.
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

/// Property: with no `card_socket` configured, `App::updater_tx` still
/// drains every message handed to it rather than filling up and blocking a
/// device's connection handler — the "logged drop" fallback the task brief
/// requires so `Effect::ToUpdater`'s arm in `ws.rs` stays total. Sent well
/// past the channel's own bound (`mpsc::channel(1024)` in `app.rs`) so the
/// assertion is actually about draining, not merely about fitting in the
/// buffer once.
///
/// Mutation: remove the `None => drain(app, rx).await` arm from
/// `cardlink::run` (leave `rx` unread). Run by hand: this test then hangs
/// past its own timeout on send number 1025, because nothing is left to
/// read `rx` and the bounded channel fills.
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

/// Property: with no `card_socket` configured, a device's `deploy_response`
/// is answered with a real `deploy_result` refusal — not silence — so it can
/// tell "no updater on this server" from "my approval was lost." This drives
/// the same `updater_tx` boundary the drain test above does, but for a real
/// paired device rather than an arbitrary string, and asserts on what that
/// device actually receives.
///
/// Mutation: in `cardlink::drain`, change the `Response` arm to fall through
/// to the generic `other => { tracing::warn!(...) }` arm instead of building
/// and delivering a refusal. Run by hand: this test's `recv_frame` then times
/// out, since the paired device receives nothing at all.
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

/// Property: an updater that accepts the connection and then goes silent —
/// never sending a line back — is the shape a genuinely hung updater takes in
/// production, distinct from every other test in this file (all of which
/// have the updater absent or gone). Ordinary traffic must still work.
///
/// This does not by itself prove `cardlink` never blocks under any load:
/// pushing enough `Response` effects at this wedged connection does
/// eventually block that one device's own connection handler, once
/// `updater_tx`'s buffer and the kernel's own socket buffer are both full —
/// see the module doc's "one real edge" note. That is a per-connection cost
/// (one device can wedge only itself, matching `cp_tx`'s own existing
/// posture) and is not what this test pins; this test pins that a *different*
/// device, and the daemon as a whole, are unaffected by an updater that is
/// connected but never answers.
///
/// Mutation: none specific to this test beyond the two already covering
/// `dial_loop`'s inner loop shape (`the_updater_dying_mid_session...` and
/// `a_malformed_frame_from...`) — this test's own job is pinning the
/// *silent-but-connected* shape those two do not cover, not a new code path
/// of its own.
#[tokio::test]
async fn an_updater_that_accepts_and_never_replies_does_not_block_other_traffic() {
    let dir = tempfile::tempdir().unwrap();
    let card_socket = dir.path().join("card.sock");
    let listener = bind_card_socket(&card_socket);
    let cfg = test_config(dir.path(), Some(card_socket));
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    // Accepted, then silent forever: both halves are kept alive (not
    // dropped) so this is the "hung," not the "gone," shape.
    let (_read, _write) = accept_updater(&listener).await;

    let paired = tokio::time::timeout(WAIT, pair_device(&cfg, "phone", &url)).await;
    assert!(
        paired.is_ok(),
        "ordinary traffic stalled behind an updater that accepted the connection and went silent"
    );

    served.handle.abort();
}

/// Property: a `card_socket` that names no listener at all does not stall
/// ordinary WebSocket traffic — pairing completes even while `cardlink`'s
/// dial loop is failing to connect and backing off in the same
/// `tokio::select!` as the WS/HTTPS listeners (`app.rs`).
///
/// This pins a specific mechanism, not just an outcome: on a single-threaded
/// runtime, a *blocking* sleep in the connect-failure backoff would hold the
/// one executor thread. Connecting to a path with no listener fails on the
/// first poll, so the dial loop would go straight from one blocking sleep to
/// the next and never yield: the daemon would not be slow, it would never
/// answer. The bound is therefore the ordinary `WAIT`, not a latency figure.
///
/// The daemon gets a single-threaded runtime on a thread of its own, and the
/// phone connects from another. Were both on one runtime, a starved executor
/// would starve the test's own timeout with it, and the mutation below would
/// be caught only by the runner's hang backstop minutes later, which is how
/// it was caught before this test was restructured.
///
/// What the bound is put on is a bare WebSocket upgrade, not the pairing.
/// Pairing is not a pure network exchange: issuing the token and the
/// server's redeem and enrol each replace `registry.json` with a file fsync
/// and a directory fsync, and it generates keys and runs a Noise handshake
/// in an unoptimised build. Beside the full suite under load, issuing a token
/// alone was measured at up to 444ms and a whole pairing past 2s, while the
/// bare upgrade stayed under 6ms. A bound on pairing measured the disk and
/// the CPU, not the dial loop. The pairing still runs afterwards, unbounded.
///
/// Mutation: replace `tokio::time::sleep(backoff).await` with
/// `std::thread::sleep(backoff)` in `cardlink::dial_loop`'s connect-failure
/// arm. Run by hand: this test then fails at `WAIT` with its own message,
/// because the daemon's one executor thread is held inside that sleep instead
/// of answering the WebSocket upgrade.
#[test]
fn card_sock_missing_at_startup_does_not_block_ordinary_traffic() {
    let dir = tempfile::tempdir().unwrap();
    let card_socket = dir.path().join("no-such-card.sock"); // never bound
    let cfg = test_config(dir.path(), Some(card_socket));

    let (addr_tx, addr_rx) = std::sync::mpsc::channel();
    let daemon_cfg = cfg.clone();
    // Detached on purpose: under the mutation below this thread never comes
    // back, and the test process ending is what ends it.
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
    // `serve` returns once its listeners are bound and before its spawned
    // tasks first run, so the address arrives even when the dial loop then
    // takes the thread.
    let addr = addr_rx
        .recv()
        .expect("the daemon thread ended before serving");
    let url = format!("ws://{addr}/ws");

    let phone_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    // The daemon answering a WebSocket upgrade is the executor running: the
    // accept and the `101` are both its work, and neither touches the disk.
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

    // And a whole pairing completes. Unbounded here on purpose: the upgrade
    // above has already shown the executor is free, and what pairing adds is
    // disk and crypto time, which is not what this test is about.
    phone_rt.block_on(pair_device(&cfg, "phone", &url));
}

/// Property: an updater that connects and then disappears mid-session (its
/// end of the socket closed) does not disrupt ordinary traffic afterward, and
/// `cardlink` redials rather than giving up.
///
/// Mutation: have `cardlink::dial_loop`'s inner loop `return` instead of
/// `break` on `Ok(None)`/read-error (ending the whole task rather than
/// falling through to the outer reconnect loop). Run by hand: this fails
/// even earlier and more severely than "cardlink stops redialling" — `run`
/// returning resolves `app.rs`'s `tokio::select!`, which ends the *entire*
/// daemon (WS, HTTPS and the control-plane link included), since `cardlink`
/// is bundled into that same select so aborting `Served::handle` stops it
/// too. This test's own `pair_device` call then fails outright with a
/// connection reset rather than timing out on the second `accept`, which is
/// arguably a sharper demonstration of why `cardlink::run` must never
/// propagate an ordinary connection failure upward.
#[tokio::test]
async fn the_updater_dying_mid_session_does_not_disrupt_ordinary_traffic() {
    let dir = tempfile::tempdir().unwrap();
    let card_socket = dir.path().join("card.sock");
    let listener = bind_card_socket(&card_socket);
    let cfg = test_config(dir.path(), Some(card_socket));
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);

    let (read, write) = accept_updater(&listener).await;
    // The updater vanishes: both halves of its end of the connection close.
    drop(read);
    drop(write);

    // Ordinary traffic is unaffected.
    let (_keys, mut client) = pair_device(&cfg, "phone", &url).await;
    client
        .send(&ClientMsg::SetPushSubscription {
            subscription: String::new(),
        })
        .await
        .unwrap();

    // And cardlink redials rather than giving up.
    let _second = accept_updater(&listener).await;

    served.handle.abort();
}

/// Property: a line from the updater that does not parse as `UpdaterToTun`
/// ends that connection outright (matching `card.sock`'s own server-side
/// posture toward a malformed line from `tunneld` — see that module's "the
/// cheapest possible cost" doc section) rather than desynchronizing and
/// misreading the next line as something it is not. `cardlink` then redials.
///
/// Mutation: have the parse-error arm `continue` the inner `tokio::select!`
/// loop instead of `break`ing it (tolerate and skip the bad line). Run by
/// hand: the second `listener.accept()` in this test then times out, because
/// the first connection is never closed and nothing redials.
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

    // tunneld closes the connection and redials rather than tolerating the
    // bad line.
    let _second = accept_updater(&listener).await;

    served.handle.abort();
}

/// Property: a line naming an updater message type this `tunneld` does not
/// know is logged and skipped, and the connection stays up: the next known
/// line on the same connection is still handled. A newer updater can then
/// add a message without taking every older tunnel's deploy channel down.
///
/// Mutation: treat an unknown type as a parse failure (`break` the read
/// loop, as before). Run by hand: the card written after the unknown line is
/// lost with the closed connection, nothing is ever published, and
/// `wait_for_update_frames` fails.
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

/// Property: a line of a type this `tunneld` *does* know, whose fields do not
/// parse, still ends the connection and redials, exactly as a line that is
/// not JSON at all does. Tolerance is for a type this build has never heard
/// of, never for a known message it cannot read.
///
/// Mutation: skip every line that fails to parse as `UpdaterToTun` instead
/// of only those naming an unknown type. Run by hand: the second accept
/// times out, because the first connection is never closed.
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
