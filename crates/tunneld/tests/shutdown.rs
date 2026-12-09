//! Deploy restarts send SIGTERM. A WebSocket Close lets the phone reconnect immediately,
//! while an abrupt reset can delay reconnection until its link timeout. Check the wire
//! result as well as serving-task completion. The test runtime outlives the daemon task, so
//! handlers can continue writing after that task ends. Removing the drain’s connection wait
//! was measured to leave the end-to-end tests passing. Test the guard mechanism separately
//! in `the_drain_waits_while_a_connection_holds_its_guard`. Trigger shutdown directly
//! because `serve` installs no process-wide signal handler. Only `main.rs` does, allowing
//! in-process tests without killing their test binary.

use proto::identity::Keys;
use proto::testing::WAIT;
use std::time::Duration;
use tunneld::config::Config;
use tunneld::registry::Registry;

/// Distinguishes normal connection closure from shutdown forced by the drain ceiling.
const STOP_BOUND: Duration = Duration::from_secs(5);
const _: () = assert!(STOP_BOUND.as_nanos() < tunneld::app::DRAIN_DEADLINE.as_nanos());

#[path = "common/tls.rs"]
mod tls;
use tls::provision_tls;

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

    // The client returns `Ok(None)` for Close, but an error for abrupt socket loss.
    // Removing the WebSocket stop arm causes an error or no response.
    match tokio::time::timeout(WAIT, client.recv()).await {
        Ok(Ok(None)) => {}
        Ok(Ok(Some(msg))) => panic!("expected the connection to be closed, got {msg:?}"),
        Ok(Err(err)) => panic!("the connection was reset rather than closed: {err}"),
        Err(_) => panic!("the connection was neither closed nor reset; nothing arrived"),
    }

    // The serving task must finish inside `STOP_BOUND`, before the drain ceiling, so a
    // restart does not wait for systemd’s stop timeout. This does not establish that task
    // completion waits on connections: removing that wait was measured to leave the
    // end-to-end tests passing. The guard test checks the ordering directly.
    tokio::time::timeout(STOP_BOUND, served.handle)
        .await
        .unwrap_or_else(|_| {
            panic!("a stop with one phone attached was still serving after {STOP_BOUND:?}")
        })
        .expect("the serving task panicked");
}

/// Shutdown may be triggered before the serving task first polls. A watch-channel send with
/// no receiver stores no value, so the trigger must persist for future subscribers.
#[tokio::test]
async fn a_trigger_pulled_before_anything_is_watching_is_still_seen() {
    let shutdown = tunneld::app::Shutdown::new();
    shutdown.trigger();

    tokio::time::timeout(STOP_BOUND, shutdown.fired())
        .await
        .expect("a trigger fired before anything subscribed was lost");
}

/// An empty connection set is already drained. Waiting only for a connection-close event
/// would hang shutdown when nobody connected.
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

/// Hyper stops tracking sockets after WebSocket upgrade. Waiting only for HTTP listeners
/// could end the process before Close frames flush. The in-process end-to-end test passes
/// with the connection wait removed, so test guard retention directly.
#[tokio::test]
async fn the_drain_waits_while_a_connection_holds_its_guard() {
    let shutdown = tunneld::app::Shutdown::new();

    // An empty set must drain immediately, or an unused daemon would wait until systemd
    // killed it.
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

    // Dropping the last connection guard must release the drain independently of listener
    // lifetime.
    drop(guard);
    tokio::time::timeout(WAIT, shutdown.connections_closed())
        .await
        .expect("the drain did not finish after the last connection let go");
}
