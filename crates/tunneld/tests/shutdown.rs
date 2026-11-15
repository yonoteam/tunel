//! What a stop does to a phone that is holding a connection.
//!
//! Every deploy stops this daemon with a `systemctl restart`, which is a
//! SIGTERM. What the operator must not get from one is a socket that simply
//! goes away: an app that reads a reset has to time its own link out before it
//! reconnects, while an app that reads a Close frame knows immediately. The
//! difference is invisible in any test that only asks whether the process
//! ended, so what is asserted here is the *shape* of the ending, on the wire.
//!
//! What this cannot see, because the runtime the test runs on outlives the
//! daemon it started: a real process that exits while a handler is still
//! writing kills the write, and in here that handler simply keeps running.
//! That is why deleting the drain's wait on open connections leaves the
//! end-to-end test green — measured, not assumed — and why the wait is pinned
//! on the mechanism instead, in the last test below.
//!
//! The trigger is fired directly rather than by signalling the test binary:
//! `serve` deliberately registers no handler (`main.rs` owns that, because a
//! handler is a process-wide effect and several test files call `serve`
//! in-process), and a test that killed its own process could assert nothing
//! afterwards.

use proto::identity::Keys;
use proto::testing::WAIT;
use std::time::Duration;
use tunneld::config::Config;
use tunneld::registry::Registry;

/// The whole stop, measured generously but well inside `DRAIN_DEADLINE` —
/// which is the point. A daemon that only finished because the drain's own
/// ceiling expired would be a daemon whose connections were dropped, and this
/// bound is what tells the two apart.
const STOP_BOUND: Duration = Duration::from_secs(5);

#[path = "common/tls.rs"]
mod tls;
use tls::provision_tls;

/// A daemon on loopback ephemeral ports, backed by a tempdir.
fn config_in(dir: &std::path::Path) -> Config {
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
        replay_cap: 64,
        wg: tunneld::config::WgParams {
            server_pub: "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA==".into(),
            endpoint: "127.0.0.1:51820".into(),
            subnet_base: "10.7.0".into(),
            dns: None,
        },
    }
}

/// An enrolled device holding an open session, exactly as a phone does.
#[tokio::test]
async fn a_stop_closes_an_open_connection_before_the_daemon_reports_itself_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    let token = Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .issue_token(60_000)
        .unwrap();
    let served = tunneld::serve(cfg.clone()).await.unwrap();
    let url = format!("ws://{}/ws", served.addr);
    let keys = Keys::generate();
    let server_pub = Keys::load(&cfg.keys_path).unwrap().noise_pub;
    let mut client = client_core::pair(&url, &token, "phone", &keys, &server_pub)
        .await
        .unwrap();

    served.shutdown.trigger();

    // The shape of the ending, which is the whole point: `client_core` reads a
    // Close frame as `Ok(None)` and a socket that went away without one as an
    // error. Without the stop arm in the WebSocket loop this arrives as an
    // error, or does not arrive at all.
    match tokio::time::timeout(WAIT, client.recv()).await {
        Ok(Ok(None)) => {}
        Ok(Ok(Some(msg))) => panic!("expected the connection to be closed, got {msg:?}"),
        Ok(Err(err)) => panic!("the connection was reset rather than closed: {err}"),
        Err(_) => panic!("the connection was neither closed nor reset; nothing arrived"),
    }

    // And then that the daemon actually ends. The serving task is what a
    // `systemctl restart` waits on, so a stop that leaves it running is a
    // restart that hangs until systemd loses patience. `STOP_BOUND` is well
    // inside the drain's own ceiling, so reaching here means the connection
    // ended rather than the ceiling expiring.
    //
    // What this does **not** prove is the ordering — that the task waits for
    // the connection rather than merely outliving it. Deleting the drain's
    // wait on open connections leaves all three tests here green, measured
    // rather than assumed. The wait is pinned separately, on the mechanism
    // itself, by `the_drain_waits_while_a_connection_holds_its_guard`.
    tokio::time::timeout(STOP_BOUND, served.handle)
        .await
        .unwrap_or_else(|_| {
            panic!("a stop with one phone attached was still serving after {STOP_BOUND:?}")
        })
        .expect("the serving task panicked");
}

/// A stop that arrives before anything has begun watching for one is still a
/// stop. The trigger is handed back by `serve` and fired from a signal, so
/// nothing orders it against the serving task's first poll — and a `watch`
/// send with no receiver yet attached stores nothing at all, which would leave
/// the daemon waiting for ever on a trigger that had already been pulled.
#[tokio::test]
async fn a_trigger_pulled_before_anything_is_watching_is_still_seen() {
    let shutdown = tunneld::app::Shutdown::new();
    shutdown.trigger();

    tokio::time::timeout(STOP_BOUND, shutdown.fired())
        .await
        .expect("a trigger fired before anything subscribed was lost");
}

/// The ordinary case — nobody is connected — must not be the one that hangs.
/// The drain waits on the set of open connections, and an empty set is a set
/// that is already done; a wait that only ends when a connection ends would
/// hold every quiet restart open until systemd lost patience.
#[tokio::test]
async fn a_stop_with_nothing_connected_ends_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    let served = tunneld::serve(cfg).await.unwrap();

    served.shutdown.trigger();

    tokio::time::timeout(STOP_BOUND, served.handle)
        .await
        .unwrap_or_else(|_| {
            panic!("a daemon with no connection was still serving {STOP_BOUND:?} after a stop")
        })
        .expect("the serving task panicked");
}

/// The drain waits for the connections, not merely for the listeners.
///
/// Hyper stops tracking a socket the moment it is upgraded — the task holding
/// the WebSocket is spawned and nothing else in the process knows it exists —
/// so a stop that waited only on the HTTP servers would report itself drained
/// with every phone still attached and exit with the Close frames written into
/// a buffer nobody flushed. That is the reset the whole path exists to avoid,
/// and it is invisible to the end-to-end test above, which passes with this
/// wait deleted. So the wait is pinned here, on the mechanism.
#[tokio::test]
async fn the_drain_waits_while_a_connection_holds_its_guard() {
    let shutdown = tunneld::app::Shutdown::new();

    // Nothing attached: an empty set is already drained, or every quiet
    // restart would hold open until systemd killed it.
    tokio::time::timeout(WAIT, shutdown.connections_closed())
        .await
        .expect("a drain with nothing connected must not wait");

    let guard = shutdown.open_guard();
    let held =
        tokio::time::timeout(Duration::from_millis(200), shutdown.connections_closed()).await;
    assert!(
        held.is_err(),
        "the drain finished while a connection was still holding its guard"
    );

    // And it is the drop that releases it, which is what makes the guard the
    // connection's own business rather than the listener's.
    drop(guard);
    tokio::time::timeout(WAIT, shutdown.connections_closed())
        .await
        .expect("the drain did not finish after the last connection let go");
}
