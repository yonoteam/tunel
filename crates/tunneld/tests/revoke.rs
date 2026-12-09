//! These tests exercise revocation with a fake root helper over the real one-line Unix
//! socket protocol. Build replies with the helper crate’s `Reply` type so changes
//! cannot bypass an independently copied fixture. Use distinct requester and target
//! enrolments to detect selecting or removing the wrong device.

use proto::identity::Keys;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tunneld::registry::Registry;
use tunneld::revoke::{self, RevokeOutcome};

struct FakeHelper {
    path: PathBuf,
    seen: Arc<Mutex<Vec<String>>>,
}

impl FakeHelper {
    fn start(dir: &Path, reply: tunel_wg_helper::Reply) -> Self {
        // Keep the name short enough for the Unix socket pathname limit, including the
        // temporary-directory prefix.
        let path = dir.join("wg.sock");
        let listener = UnixListener::bind(&path).expect("the fake helper binds");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let line = serde_json::to_string(&reply).expect("the helper's reply serializes");
        let recorded = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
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
        Self { path, seen }
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

fn app_for(dir: &Path, wg_helper_socket: PathBuf) -> tunneld::App {
    let (cp_tx, _cp_rx) = tokio::sync::mpsc::channel(16);
    let (updater_tx, _updater_rx) = tokio::sync::mpsc::channel(16);
    tunneld::App {
        hub: tokio::sync::Mutex::new(tunneld::hub::Hub::new(16)),
        keys: Keys::generate(),
        registry_path: dir.join("registry.json"),
        cp_tx,
        updater_tx,
        deploy_decisions: Default::default(),
        direct: tokio::sync::Mutex::new(std::collections::HashMap::new()),
        dictation_direct: tokio::sync::Mutex::new(std::collections::HashMap::new()),
        answers: Default::default(),
        wg: tunneld::config::WgParams {
            server_pub: String::new(),
            endpoint: String::new(),
            subnet_base: "10.7.0".to_string(),
            dns: None,
        },
        vapid_pem: b"test-vapid-key-placeholder".to_vec(),
        registry_lock: tokio::sync::Mutex::new(()),
        handshake_timeout: std::time::Duration::from_secs(10),
        refusals: tunneld::app::RecentRefusals::default(),
        cp_link_refusals: std::sync::atomic::AtomicU64::new(0),
        previews: tunneld::preview::TokenStore::default(),
        dictation: tunneld::dictation::DictationIngressStore::default(),
        wg_helper_socket,
        revoked: tokio::sync::broadcast::channel(8).0,
        admin_socket: dir.join("admin.sock"),
        tunel_origin: "https://10.7.0.1:8443".to_string(),
        relays: tunneld::app_relay::AppRelays::for_test(21640..=21649),
        test_tunnel_address_base: None,
        pairing: Default::default(),
        nonces: std::sync::Arc::new(
            proto::freshness::NonceLog::open(
                &dir.join("registry.json.nonces"),
                proto::freshness::FRESHNESS_WINDOW_MS,
            )
            .unwrap(),
        ),
    }
}

/// The helper records a tunnel address when supplied because phone revocation requires
/// a known peer address.
fn enrol(app: &tunneld::App, keys: &Keys, name: &str, ip: Option<&str>) -> String {
    let mut registry = Registry::load_or_create(&app.registry_path).unwrap();
    let device = registry
        .enroll(name, &keys.noise_pub, &keys.device_id())
        .unwrap();
    if let Some(ip) = ip {
        registry
            .note_seen(
                &device.device_id,
                ip.parse().unwrap(),
                1_700_000_000_000,
                "10.7.0",
            )
            .unwrap();
    }
    device.device_id
}

/// The helper preserves payload bytes and signature exactly as `session.rs` passes them
/// to `revoke::run`.
fn signed_revoke(requester: &Keys, target: &str) -> (String, String) {
    let payload = serde_json::json!({
        "action": "revoke_device",
        "device_id": target,
        "nonce": "n-revoke",
    });
    let body = proto::identity::signed_body(requester, &payload);
    (
        body["payload"].as_str().unwrap().to_string(),
        body["sig"].as_str().unwrap().to_string(),
    )
}

fn still_enrolled(app: &tunneld::App, device_id: &str) -> bool {
    Registry::load_or_create(&app.registry_path)
        .unwrap()
        .device(device_id)
        .is_some()
}

/// The helper’s `unknown-address` confirms no live peer holds the recorded address,
/// including after an earlier removal. Continue with identity removal and connection
/// closure, returning no peer key, or the phone could never clear the row. Deleting this
/// exception was measured to return `HelperSaid` and fail this test while the other tests
/// passed.
#[tokio::test]
async fn a_peer_already_gone_is_a_job_done_and_the_removal_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let helper = FakeHelper::start(
        dir.path(),
        tunel_wg_helper::Reply::no(tunel_wg_helper::REASON_UNKNOWN_ADDRESS),
    );
    let app = app_for(dir.path(), helper.path.clone());
    let requester = Keys::generate();
    let victim = Keys::generate();
    let asker = enrol(&app, &requester, "the operator's phone", Some("10.7.0.2"));
    let target = enrol(&app, &victim, "the lost phone", Some("10.7.0.3"));
    let mut closed = app.revoked.subscribe();
    let (payload, sig) = signed_revoke(&requester, &target);

    let outcome = revoke::run(&app, &asker, &target, &payload, &sig).await;

    assert_eq!(
        outcome,
        RevokeOutcome::Ok { peer_pub: None },
        "a peer that was already gone must not stop the removal"
    );
    assert!(
        !still_enrolled(&app, &target),
        "the identity survived a revoke that reported success"
    );
    assert!(
        still_enrolled(&app, &asker),
        "the requesting device was removed instead of the target"
    );
    assert_eq!(
        closed.try_recv().unwrap(),
        target,
        "the revoked device's connections were never told to close"
    );
}

#[tokio::test]
async fn a_revoke_removes_the_peer_then_the_identity_then_closes_the_sockets() {
    let dir = tempfile::tempdir().unwrap();
    let helper = FakeHelper::start(
        dir.path(),
        tunel_wg_helper::Reply::ok("cGVlci1wdWJsaWMta2V5LWJhc2U2NC0zMmJ5dGVzLXBhZA=".into()),
    );
    let app = app_for(dir.path(), helper.path.clone());
    let requester = Keys::generate();
    let victim = Keys::generate();
    let asker = enrol(&app, &requester, "the operator's phone", Some("10.7.0.2"));
    let target = enrol(&app, &victim, "the lost phone", Some("10.7.0.3"));
    let mut closed = app.revoked.subscribe();
    let (payload, sig) = signed_revoke(&requester, &target);

    let outcome = revoke::run(&app, &asker, &target, &payload, &sig).await;

    assert_eq!(
        outcome,
        RevokeOutcome::Ok {
            peer_pub: Some("cGVlci1wdWJsaWMta2V5LWJhc2U2NC0zMmJ5dGVzLXBhZA=".into())
        }
    );
    assert!(!still_enrolled(&app, &target));
    assert_eq!(closed.try_recv().unwrap(), target);
}

/// Parse and verify the daemon’s envelope through the helper’s own code. It must name the
/// target device and address but carry the requester’s signing key. Independent field
/// inspection would not establish that the root helper accepts the request.
#[tokio::test]
async fn the_request_names_the_target_and_carries_the_requesters_signature() {
    let dir = tempfile::tempdir().unwrap();
    let helper = FakeHelper::start(dir.path(), tunel_wg_helper::Reply::ok("peer-key".into()));
    let app = app_for(dir.path(), helper.path.clone());
    let requester = Keys::generate();
    let victim = Keys::generate();
    let asker = enrol(&app, &requester, "the operator's phone", Some("10.7.0.2"));
    let target = enrol(&app, &victim, "the lost phone", Some("10.7.0.9"));
    let (payload, sig) = signed_revoke(&requester, &target);

    let outcome = revoke::run(&app, &asker, &target, &payload, &sig).await;
    assert!(matches!(outcome, RevokeOutcome::Ok { .. }), "{outcome:?}");

    let sent = helper.requests();
    assert_eq!(sent.len(), 1, "one request, one connection");
    let request: tunel_wg_helper::Request =
        serde_json::from_str(&sent[0]).expect("the helper parses what this daemon sends");
    assert_eq!(request.action, tunel_wg_helper::ACTION_REVOKE_DEVICE);
    assert_eq!(request.device_id, target, "the envelope names the target");
    assert_eq!(request.ip, "10.7.0.9", "the target's own tunnel address");
    assert_eq!(request.last_seen_at, 1_700_000_000_000);
    assert_eq!(
        request.sign_pub,
        requester.device_id(),
        "the signing key is the requester's, never the target's"
    );
    assert_ne!(
        request.sign_pub, request.device_id,
        "the requester and the target must not have been collapsed into one"
    );

    assert!(tunel_wg_helper::is_enrolled_key(
        &app.registry_path,
        &request.sign_pub
    ));
    assert_eq!(
        tunel_wg_helper::verify::check_signature(&request, true),
        tunel_wg_helper::verify::Verdict::Allowed,
        "the root helper would refuse the request this daemon built"
    );
}

/// Revocation reports `IdentityNotRemoved` if the peer was removed but the registry
/// save failed. Reporting success would conceal partial revocation.
#[tokio::test]
async fn a_registry_that_will_not_take_the_removal_is_not_reported_as_success() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root ignores the directory permissions this test relies on");
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    let helper = FakeHelper::start(dir.path(), tunel_wg_helper::Reply::ok("peer-key".into()));
    let app = app_for(&state, helper.path.clone());
    let requester = Keys::generate();
    let victim = Keys::generate();
    let asker = enrol(&app, &requester, "the operator's phone", Some("10.7.0.2"));
    let target = enrol(&app, &victim, "the lost phone", Some("10.7.0.3"));
    let mut closed = app.revoked.subscribe();
    let (payload, sig) = signed_revoke(&requester, &target);

    // Prevent directory writes to make atomic rename-based registry saving fail.
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o555)).unwrap();
    let outcome = revoke::run(&app, &asker, &target, &payload, &sig).await;
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();

    match &outcome {
        RevokeOutcome::IdentityNotRemoved { peer_pub, error } => {
            assert_eq!(peer_pub.as_deref(), Some("peer-key"));
            assert!(!error.is_empty(), "the operator is told nothing went wrong");
        }
        other => panic!("a half-finished revoke was reported as {other:?}"),
    }
    assert!(
        still_enrolled(&app, &target),
        "the record was removed after all, so this test proves nothing"
    );
    assert!(
        closed.try_recv().is_err(),
        "sockets were closed on a removal that did not complete"
    );
}

/// Enforce self-revocation refusal at the server even when a client bypasses the missing
/// slider.
#[tokio::test]
async fn a_device_cannot_revoke_itself() {
    let dir = tempfile::tempdir().unwrap();
    let helper = FakeHelper::start(dir.path(), tunel_wg_helper::Reply::ok("peer-key".into()));
    let app = app_for(dir.path(), helper.path.clone());
    let requester = Keys::generate();
    let other = Keys::generate();
    let asker = enrol(&app, &requester, "the operator's phone", Some("10.7.0.2"));
    enrol(&app, &other, "another phone", Some("10.7.0.3"));
    let (payload, sig) = signed_revoke(&requester, &asker);

    let outcome = revoke::run(&app, &asker, &asker, &payload, &sig).await;

    assert_eq!(outcome, RevokeOutcome::Refused(revoke::REFUSED_SELF));
    assert!(still_enrolled(&app, &asker));
    assert!(
        helper.requests().is_empty(),
        "a refusal before acting must not reach the helper"
    );
}

#[tokio::test]
async fn a_target_this_server_does_not_have_is_refused_before_anything_is_touched() {
    let dir = tempfile::tempdir().unwrap();
    let helper = FakeHelper::start(dir.path(), tunel_wg_helper::Reply::ok("peer-key".into()));
    let app = app_for(dir.path(), helper.path.clone());
    let requester = Keys::generate();
    let other = Keys::generate();
    let asker = enrol(&app, &requester, "the operator's phone", Some("10.7.0.2"));
    enrol(&app, &other, "another phone", Some("10.7.0.3"));
    let (payload, sig) = signed_revoke(&requester, "nobody");

    let outcome = revoke::run(&app, &asker, "nobody", &payload, &sig).await;

    assert_eq!(
        outcome,
        RevokeOutcome::Refused(revoke::REFUSED_UNKNOWN_DEVICE)
    );
    assert!(helper.requests().is_empty());
}

/// Without a recorded tunnel address, removing only the identity could leave an active
/// peer. Refuse phone removal and require the desk procedure.
#[tokio::test]
async fn a_record_with_no_tunnel_address_is_refused_rather_than_half_removed() {
    let dir = tempfile::tempdir().unwrap();
    let helper = FakeHelper::start(dir.path(), tunel_wg_helper::Reply::ok("peer-key".into()));
    let app = app_for(dir.path(), helper.path.clone());
    let requester = Keys::generate();
    let victim = Keys::generate();
    let asker = enrol(&app, &requester, "the operator's phone", Some("10.7.0.2"));
    let target = enrol(&app, &victim, "the dead enrolment", None);
    let (payload, sig) = signed_revoke(&requester, &target);

    let outcome = revoke::run(&app, &asker, &target, &payload, &sig).await;

    assert_eq!(outcome, RevokeOutcome::Refused(revoke::REFUSED_REGISTRY));
    assert!(
        still_enrolled(&app, &target),
        "an identity-only removal happened"
    );
    assert!(helper.requests().is_empty());
}

/// Two app enrolments can share one phone’s tunnel. Removing that peer would disconnect the
/// other enrolment, so refuse the ambiguous address.
#[tokio::test]
async fn a_tunnel_address_two_enrolments_claim_is_refused_rather_than_guessed() {
    let dir = tempfile::tempdir().unwrap();
    let helper = FakeHelper::start(dir.path(), tunel_wg_helper::Reply::ok("peer-key".into()));
    let app = app_for(dir.path(), helper.path.clone());
    let requester = Keys::generate();
    let victim = Keys::generate();
    let roommate = Keys::generate();
    let asker = enrol(&app, &requester, "the operator's phone", Some("10.7.0.2"));
    let target = enrol(&app, &victim, "the old enrolment", Some("10.7.0.3"));
    enrol(&app, &roommate, "the re-paired app", Some("10.7.0.3"));
    let (payload, sig) = signed_revoke(&requester, &target);

    let outcome = revoke::run(&app, &asker, &target, &payload, &sig).await;

    assert_eq!(outcome, RevokeOutcome::Refused(revoke::REFUSED_PEER_SHARED));
    assert!(still_enrolled(&app, &target));
    assert!(helper.requests().is_empty());
}

/// The helper requires a desk install and cannot arrive in a deploy bundle. Refuse without
/// identity removal when its socket has no listener.
#[tokio::test]
async fn a_helper_that_is_not_installed_refuses_the_revoke_and_removes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_for(dir.path(), dir.path().join("nothing-here.sock"));
    let requester = Keys::generate();
    let victim = Keys::generate();
    let asker = enrol(&app, &requester, "the operator's phone", Some("10.7.0.2"));
    let target = enrol(&app, &victim, "the lost phone", Some("10.7.0.3"));
    let mut closed = app.revoked.subscribe();
    let (payload, sig) = signed_revoke(&requester, &target);

    let outcome = revoke::run(&app, &asker, &target, &payload, &sig).await;

    assert_eq!(
        outcome,
        RevokeOutcome::Refused(revoke::REFUSED_HELPER_UNAVAILABLE)
    );
    assert!(
        still_enrolled(&app, &target),
        "an identity went while the tunnel peer stayed"
    );
    assert!(closed.try_recv().is_err());
}

/// Revocation preserves helper refusal words except the successful `unknown-address`
/// case. They identify tunnel failures distinct from this daemon’s own refusals. Use
/// the helper’s constants so the test follows its protocol spellings.
#[tokio::test]
async fn every_other_word_the_helper_says_stops_the_run() {
    for reason in [
        tunel_wg_helper::REASON_BAD_SIGNATURE,
        tunel_wg_helper::REASON_NOT_THIS_DEVICE,
        tunel_wg_helper::REASON_SERVER_ADDRESS,
        tunel_wg_helper::REASON_PEER_ENROLLED_AFTER_RECORD,
        tunel_wg_helper::REASON_WG_FAILED,
        tunel_wg_helper::REASON_CONF_FAILED,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let helper = FakeHelper::start(dir.path(), tunel_wg_helper::Reply::no(reason));
        let app = app_for(dir.path(), helper.path.clone());
        let requester = Keys::generate();
        let victim = Keys::generate();
        let asker = enrol(&app, &requester, "the operator's phone", Some("10.7.0.2"));
        let target = enrol(&app, &victim, "the lost phone", Some("10.7.0.3"));
        let mut closed = app.revoked.subscribe();
        let (payload, sig) = signed_revoke(&requester, &target);

        let outcome = revoke::run(&app, &asker, &target, &payload, &sig).await;

        assert_eq!(
            outcome,
            RevokeOutcome::HelperSaid(reason.to_string()),
            "{reason} was not carried back as the helper said it"
        );
        assert!(
            still_enrolled(&app, &target),
            "{reason} stopped the run and the identity went anyway"
        );
        assert!(
            closed.try_recv().is_err(),
            "{reason} stopped the run and the sockets were closed anyway"
        );
    }
}

// The helper socket is an optional override. Like preview, its default must work without a
// config edit because phone bundles carry no config files.

/// Place `extra` before `[wg]` so TOML reads its top-level keys correctly. Configured paths
/// need not exist because `Config::load` only parses.
fn minimal_toml(dir: &Path, extra: &str) -> String {
    format!(
        r#"
listen = "127.0.0.1:0"
unix_socket = "{unix_socket}"
keys_path = "{keys}"
registry_path = "{registry}"
vapid_key_path = "{vapid}"
ca_cert_path = "{ca}"
ws_url_hint = "wss://127.0.0.1/ws"
http_listen = "127.0.0.1:0"
tls_cert_path = "{cert}"
tls_key_path = "{key}"
https_listen = "127.0.0.1:0"
pwa_dir = "{pwa}"
{extra}

[wg]
server_pub = "c2VydmVyLXB1YmtleS0zMmJ5dGVzLWJhc2U2NA=="
endpoint = "127.0.0.1:51820"
"#,
        unix_socket = dir.join("cp.sock").display(),
        keys = dir.join("keys.json").display(),
        registry = dir.join("registry.json").display(),
        vapid = dir.join("vapid.pem").display(),
        ca = dir.join("ca.pem").display(),
        cert = dir.join("tls.crt").display(),
        key = dir.join("tls.key").display(),
        pwa = dir.join("pwa").display(),
        extra = extra,
    )
}

fn load_config(dir: &Path, extra: &str) -> tunneld::config::Config {
    let path = dir.join("tunneld.toml");
    std::fs::write(&path, minimal_toml(dir, extra)).unwrap();
    tunneld::config::Config::load(&path).expect("a fully-specified config loads")
}

/// Derive a missing helper socket beside the control-plane socket. This matches
/// `install-wg-helper.sh` and the state directory allowed by `ReadWritePaths`. Removing the
/// fill from `Config::load` was measured to return `None` and fail this test.
#[test]
fn a_config_naming_no_helper_socket_gets_the_sibling_of_the_control_plane_one() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = load_config(dir.path(), "");
    assert_eq!(
        cfg.wg_helper_socket.as_deref(),
        Some(dir.path().join("wg-helper.sock").as_path()),
        "the derived path must be the one the installer binds"
    );
    assert_eq!(
        cfg.wg_helper_socket_path(),
        dir.path().join("wg-helper.sock")
    );
}

/// Parse the key from TOML to catch serde naming mistakes that struct literals bypass.
#[test]
fn a_config_may_name_the_helper_socket_itself() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = load_config(
        dir.path(),
        &format!(
            r#"wg_helper_socket = "{}""#,
            dir.path().join("elsewhere.sock").display()
        ),
    );
    assert_eq!(
        cfg.wg_helper_socket.as_deref(),
        Some(dir.path().join("elsewhere.sock").as_path())
    );
}

/// Configs built directly can leave `wg_helper_socket` absent. The accessor must apply the
/// same default as file loading.
#[test]
fn a_config_built_in_code_still_resolves_a_helper_socket() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = load_config(dir.path(), "");
    cfg.wg_helper_socket = None;
    assert_eq!(
        cfg.wg_helper_socket_path(),
        dir.path().join("wg-helper.sock")
    );
}
