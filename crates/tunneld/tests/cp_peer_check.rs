//! `Config::cp_peer_check`, covering the two things `tests/cp_fence.rs` and
//! `cplink.rs`'s own unit tests do not: that the field actually deserializes
//! from TOML under its own key name (rather than merely existing as a Rust
//! struct field nothing ever parses into), that a misspelled key or an empty
//! value is refused at load rather than silently loading with the check
//! off, and that `app.rs`'s wiring from a parsed `Config` through to
//! `cplink::run_unix`'s *production* `read_proc_cgroup` (no injected reader)
//! actually refuses a real connection end to end.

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

/// A minimal, syntactically complete `tunneld.toml` for `dir`, with `extra`
/// inserted above the `[wg]` table (matching `deploy/tunneld.toml.example`'s
/// own ordering rule: every top-level key must appear before `[wg]`, or TOML
/// parses it as `wg.<key>` instead). Paths are written but the files behind
/// them are not created — `Config::load` only parses TOML; nothing here
/// calls `tunneld::serve`, which is what would need them to exist.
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

/// Writes `extra` into a minimal config in a fresh temp directory and loads
/// it. The directory is dropped at the end of the call: `Config::load` only
/// parses, so nothing behind those paths is ever opened.
fn try_load(extra: &str) -> anyhow::Result<Config> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tunneld.toml");
    std::fs::write(&path, minimal_toml(dir.path(), extra)).unwrap();
    Config::load(&path)
}

fn load_config_from(extra: &str) -> Config {
    try_load(extra).expect("a fully-specified config should load")
}

/// Property: `cp_peer_check` parses from a TOML file under exactly that key
/// name — the only thing that would have caught a serde attribute typo (e.g.
/// `#[serde(rename = ...)]` accidentally left over from a refactor) that a
/// Rust struct literal in every other test here cannot reach, since a struct
/// literal never goes through `toml::from_str` at all.
///
/// Mutation: rename the field to `cp_peer_chek` in `config.rs` (a typo that
/// would compile everywhere a struct literal names it explicitly, since
/// every one of those would need the same rename) — this test fails because
/// the TOML key `cp_peer_check` no longer matches anything and, without
/// `deny_unknown_fields`, would silently parse as `None`; with it (this
/// round's own fix), it fails loudly instead, but either way `Some(...)`
/// stops being produced.
#[test]
fn cp_peer_check_deserializes_from_its_own_toml_key() {
    let cfg = load_config_from(r#"cp_peer_check = "tunel-cp.service""#);
    assert_eq!(
        cfg.cp_peer_check,
        Some(tunneld::config::PeerCheck::Unit("tunel-cp.service".into()))
    );
}

/// Property: a config with no `cp_peer_check` key at all still loads, and
/// the check is **on**, resolving to `tunel-cp.service`. The default lives
/// in the binary because a deploy bundle can carry no config file: a key the
/// check *needed* would make it reachable only from the keyboard.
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

/// Property: `false` is the spelling that turns the check off, and the boot
/// log can tell it apart from the default. Every stack that is not a real
/// deployment writes it — the walkthrough runs the control plane as a plain
/// child whose cgroup is the test runner's.
///
/// Mutation: collapse the three-way resolution to a `#[serde(default)]`
/// returning the unit — `false` then has nowhere to land and this fails.
#[test]
fn false_turns_the_check_off_and_says_so() {
    let cfg = load_config_from("cp_peer_check = false");
    assert_eq!(cfg.resolved_peer_check(), (None, "off"));
}

/// Property: a named unit is reported as *configured*, not as *default* —
/// the boot log distinguishes three outcomes, and with no `preview_refused`
/// shape on the wire it is the only place a refusal can be diagnosed.
///
/// Mutation: return `"default"` for the `Unit` arm — this fails.
#[test]
fn a_unit_name_is_configured() {
    let cfg = load_config_from(r#"cp_peer_check = "tunel-cp.service""#);
    assert_eq!(
        cfg.resolved_peer_check(),
        (Some("tunel-cp.service".to_string()), "configured")
    );
}

/// Property: `true` and `""` are both refused at load, and the error names
/// the spelling that turns the check off. `true` names no unit and would
/// have to guess one; `""` would match the leading empty segment of every
/// absolute cgroup path, silently disabling the check while still reading as
/// configured. An operator who reaches for either is asking for one of the
/// two real answers, so the message has to carry them.
///
/// Mutation: replace the hand-written `Deserialize` with
/// `#[serde(untagged)]` — the error becomes "data did not match any variant"
/// and this fails, which is the whole reason the visitor is written by hand.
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

/// Property: a misspelled key is rejected at load rather than silently
/// parsing as `None`. A config that reads `cp_peer_chek = "tunel-cp.service"`
/// looks, to the operator, like the check is on; without
/// `deny_unknown_fields` it loads with the check off and nothing says so.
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

/// Property: `app.rs`'s wiring — `cfg.cp_peer_check.clone()` handed to
/// `cplink::run_unix` alongside the *production* `cplink::read_proc_cgroup`,
/// not an injected reader — actually refuses a real connection whose real
/// cgroup does not name the configured unit. Every other peer-check test in
/// this crate injects a fake `cgroup_reader`; this is the one place a real
/// `tunneld::serve` call is driven with the check on, so nothing about
/// `app.rs`'s plumbing between `Config` and `run_unix` is taken on faith.
///
/// This test's own connecting pid is the test process's own — real,
/// whatever cgroup `cargo test` itself happens to run under — so the
/// configured unit only has to be a string that pid's own cgroup could not
/// plausibly contain as a whole segment.
///
/// Mutation: in `app.rs`, change `crate::cplink::run_unix(cp_app, unix,
/// cp_rx, cp_peer_check, crate::cplink::read_proc_cgroup)` to pass `None`
/// instead of `cp_peer_check` — the connection is then served regardless of
/// configuration, and the assertion that it was refused and stored nothing
/// fails.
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
        // Not a whole segment of this (or any ordinary) process's real
        // cgroup path — the point of this test is that nothing here is
        // injected, so this string only has to be implausible, not crafted.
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
    // Best-effort, as in `cplink.rs`'s own accept-path tests: the server may
    // already have closed its end by the time this write happens, which is
    // exactly the property under test.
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

/// Property: a misspelled key inside `[wg]` is rejected at load, not just a
/// misspelled top-level key. `WgParams` is a nested `Deserialize` struct
/// with its own optional, defaulted fields (`subnet_base`, `dns`), so
/// `deny_unknown_fields` on the outer `Config` alone does not reach inside
/// it — each `#[derive(Deserialize)]` struct needs its own attribute.
///
/// Mutation: remove `#[serde(deny_unknown_fields)]` from `WgParams` in
/// `config.rs` — this test fails because the misspelled `subnet_bas` key
/// silently loads (ignored) and `Config::load` returns `Ok`.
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
