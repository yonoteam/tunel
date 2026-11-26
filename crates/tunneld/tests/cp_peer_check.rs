//! Test TOML deserialization and validation of `cp_peer_check`, plus its production wiring
//! through `app.rs` to `cplink::run_unix` and `read_proc_cgroup`. Struct literals and
//! injected readers cannot exercise these boundaries.

use proto::frame::{Frame, PROTO_V};
use proto::link::CpToTun;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tunneld::config::Config;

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

/// Insert top-level keys before `[wg]`, or TOML reads them as `wg.<key>`. The paths need
/// not exist because `Config::load` parses configuration without starting the daemon.
fn minimal_toml(dir: &std::path::Path, extra: &str) -> String {
    format!(
        r#"
listen = "127.0.0.1:0"
unix_socket = "{unix_socket}"
keys_path = "{keys_path}"
registry_path = "{registry_path}"
vapid_key_path = "{vapid_key_path}"
ca_cert_path = "{ca_cert_path}"
ws_url_hint = "wss://127.0.0.1/ws"
http_listen = "127.0.0.1:0"
tls_cert_path = "{tls_cert_path}"
tls_key_path = "{tls_key_path}"
https_listen = "127.0.0.1:0"
pwa_dir = "{pwa_dir}"
{extra}

[wg]
server_pub = "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA=="
endpoint = "127.0.0.1:51820"
"#,
        unix_socket = dir.join("cp.sock").display(),
        keys_path = dir.join("keys.json").display(),
        registry_path = dir.join("registry.json").display(),
        vapid_key_path = dir.join("vapid.pem").display(),
        ca_cert_path = dir.join("ca.pem").display(),
        tls_cert_path = dir.join("tls.crt").display(),
        tls_key_path = dir.join("tls.key").display(),
        pwa_dir = dir.join("pwa").display(),
        extra = extra,
    )
}

/// Dropping the temporary directory is safe because `Config::load` does not open the
/// configured paths.
fn try_load(extra: &str) -> anyhow::Result<Config> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tunneld.toml");
    std::fs::write(&path, minimal_toml(dir.path(), extra)).unwrap();
    Config::load(&path)
}

fn load_config_from(extra: &str) -> Config {
    try_load(extra).expect("a fully-specified config should load")
}

/// Parsing TOML catches a serde field-name typo that struct literals bypass.
///
/// Mutation: rename the field to `cp_peer_chek` in `config.rs` — this test
/// fails because the TOML key `cp_peer_check` no longer matches anything.
/// Without `deny_unknown_fields`, it silently parses as `None`; with the
/// attribute, loading fails, but either way `Some(...)` stops being produced.
#[test]
fn cp_peer_check_deserializes_from_its_own_toml_key() {
    let cfg = load_config_from(r#"cp_peer_check = "tunel-cp.service""#);
    assert_eq!(
        cfg.cp_peer_check,
        Some(tunneld::config::PeerCheck::Unit("tunel-cp.service".into()))
    );
}

/// A missing key must enable `tunel-cp.service` checking. Deploy bundles cannot carry
/// config files, so requiring a rendered key would prevent phone updates from enabling the
/// check.
///
/// Mutation: make `resolved_peer_check`'s `None` arm return `(None, "off")`
/// — this test fails, because an existing server that names no key would
/// silently keep accepting any process running as the operator.
#[test]
fn an_absent_key_means_the_check_is_on_by_default() {
    let cfg = load_config_from("");
    assert_eq!(
        cfg.resolved_peer_check(),
        (Some("tunel-cp.service".to_string()), "default")
    );
}

/// The explicit value `false` must resolve to `off`, distinguishable from the default in
/// the boot log. The walkthrough needs this because its control plane inherits the test
/// runner’s cgroup. A defaulted unit alone cannot represent explicit disabling.
///
/// Mutation: collapse the three-way resolution to a `#[serde(default)]`
/// returning the unit — `false` then has no matching value and this fails.
#[test]
fn false_turns_the_check_off_and_says_so() {
    let cfg = load_config_from("cp_peer_check = false");
    assert_eq!(cfg.resolved_peer_check(), (None, "off"));
}

/// A refused control-plane connection sends no cause on the wire. The boot log must
/// distinguish an explicitly configured unit from the default so the operator can diagnose
/// the effective setting. Returning `"default"` for `PeerCheck::Unit` fails this test.
#[test]
fn a_unit_name_is_configured() {
    let cfg = load_config_from(r#"cp_peer_check = "tunel-cp.service""#);
    assert_eq!(
        cfg.resolved_peer_check(),
        (Some("tunel-cp.service".to_string()), "configured")
    );
}

/// The configuration parser rejects `true`, which names no unit, and `""`, which could
/// match an empty segment in every absolute cgroup path. Name `cp_peer_check = false`
/// in the error so the operator can disable the check explicitly.
///
/// Mutation: replace the hand-written `Deserialize` with
/// `#[serde(untagged)]` — the error becomes "data did not match any variant"
/// and this fails, which is the reason the visitor is written by hand.
#[test]
fn true_and_empty_are_refused_with_the_fix_named() {
    for bad in ["cp_peer_check = true", r#"cp_peer_check = """#] {
        let err = try_load(bad)
            .expect_err(&format!("`{bad}` loaded successfully"))
            .to_string();
        assert!(
            err.contains("cp_peer_check = false"),
            "the error must say how to turn it off: {err}"
        );
    }
}

/// The configuration parser rejects a misspelled key instead of silently using the
/// default. Without `Config`’s `deny_unknown_fields`, `cp_peer_chek` would be ignored
/// and the explicitly requested unit would never be checked.
///
/// Mutation: remove `#[serde(deny_unknown_fields)]` from `Config` — this
/// test fails because the misspelled key silently loads, `Config::load`
/// returns `Ok`, and the assertion that it is `Err` fails.
#[test]
fn a_misspelled_config_key_is_rejected_at_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tunneld.toml");
    std::fs::write(
        &path,
        minimal_toml(dir.path(), r#"cp_peer_chek = "tunel-cp.service""#),
    )
    .unwrap();

    let result = Config::load(&path);
    assert!(
        result.is_err(),
        "a config with a misspelled cp_peer_check key loaded successfully: {result:?}"
    );
}

/// The test exercises a real connection with the production cgroup reader and a
/// configured unit absent from the test process’s cgroup. Injected-reader tests cannot
/// establish that `app.rs` passes the configuration to `cplink::run_unix`. Passing
/// `None` there admits the connection and stores the frame, failing this test.
#[tokio::test]
async fn a_configured_peer_check_refuses_a_real_connection_via_the_real_reader() {
    let dir = tempfile::tempdir().unwrap();
    let ca = tunneld::provision::generate_ca("127.0.0.1").unwrap();
    let (cert_pem, key_pem) = tunneld::provision::generate_server_cert(&ca, "127.0.0.1").unwrap();
    let tls_cert_path = dir.path().join("tls.crt");
    let tls_key_path = dir.path().join("tls.key");
    std::fs::write(&tls_cert_path, cert_pem).unwrap();
    std::fs::write(&tls_key_path, key_pem).unwrap();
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
        // Use an implausible unit name absent from the test process’s real cgroup. No
        // cgroup reader is injected.
        cp_peer_check: Some(tunneld::config::PeerCheck::Unit(
            "definitely-not-a-real-systemd-unit-8f3c1a".to_string(),
        )),
        replay_cap: 4096,
        wg: tunneld::config::WgParams {
            server_pub: "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA==".into(),
            endpoint: "127.0.0.1:51820".into(),
            subnet_base: "10.7.0".into(),
            dns: None,
        },
    };

    let served = tunneld::serve(cfg.clone()).await.unwrap();

    let mut client = tokio::net::UnixStream::connect(&cfg.unix_socket)
        .await
        .unwrap();
    let line = serde_json::to_string(&CpToTun::Deliver {
        channel: "control".into(),
        frame: frame_on("control", "file_window", "should never be stored"),
    })
    .unwrap();
    // The peer check may close the connection before this write. Ignore write failure and
    // assert closure plus absence of stored frames.
    let _ = client.write_all(format!("{line}\n").as_bytes()).await;

    let mut buf = [0u8; 8];
    let result = tokio::time::timeout(proto::testing::WAIT, client.read(&mut buf))
        .await
        .expect("timed out waiting for the refused connection to close");
    match result {
        Ok(0) => {}
        Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => {}
        other => panic!(
            "a connection refused by the real, configured peer check was not closed: {other:?}"
        ),
    }

    assert!(
        matches!(
            served.app.hub.lock().await.replay("control", 0, 0),
            proto::replay::Replay::Complete(f) if f.is_empty()
        ),
        "a frame from a connection the real, configured peer check should have refused was \
         stored anyway"
    );

    served.handle.abort();
}

/// Nested `WgParams` needs its own `deny_unknown_fields`. The attribute on `Config` does
/// not reject unknown keys inside `[wg]`. Removing the nested attribute makes `subnet_bas`
/// silently load and fails this test.
#[test]
fn a_misspelled_wg_key_is_rejected_at_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tunneld.toml");
    let toml = format!(
        r#"
listen = "127.0.0.1:0"
unix_socket = "{unix_socket}"
keys_path = "{keys_path}"
registry_path = "{registry_path}"
vapid_key_path = "{vapid_key_path}"
ca_cert_path = "{ca_cert_path}"
ws_url_hint = "wss://127.0.0.1/ws"
http_listen = "127.0.0.1:0"
tls_cert_path = "{tls_cert_path}"
tls_key_path = "{tls_key_path}"
https_listen = "127.0.0.1:0"
pwa_dir = "{pwa_dir}"

[wg]
server_pub = "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA=="
endpoint = "127.0.0.1:51820"
subnet_bas = "10.7.0"
"#,
        unix_socket = dir.path().join("cp.sock").display(),
        keys_path = dir.path().join("keys.json").display(),
        registry_path = dir.path().join("registry.json").display(),
        vapid_key_path = dir.path().join("vapid.pem").display(),
        ca_cert_path = dir.path().join("ca.pem").display(),
        tls_cert_path = dir.path().join("tls.crt").display(),
        tls_key_path = dir.path().join("tls.key").display(),
        pwa_dir = dir.path().join("pwa").display(),
    );
    std::fs::write(&path, toml).unwrap();

    let result = Config::load(&path);
    assert!(
        result.is_err(),
        "a config with a misspelled [wg] key loaded successfully: {result:?}"
    );
}
