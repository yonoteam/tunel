//! Taking a device's access away, against a fake root helper.
//!
//! The helper here is a real unix socket speaking the real protocol — one JSON
//! line in, one JSON line out — and every reply it gives is built from the
//! helper crate's own `Reply` type rather than from a string literal that
//! agrees with it by inspection. A test that hand-wrote those replies would go
//! on passing after the helper changed what it says.
//!
//! **The registry fixture always holds more than one device.** A list with one
//! entry cannot tell "found the target" from "took whatever was there", and
//! the whole act turns on the requester and the target being different
//! devices.

use proto::identity::Keys;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tunneld::registry::Registry;
use tunneld::revoke::{self, RevokeOutcome};

/// A helper that answers every connection with the same reply and keeps the
/// request lines it was sent.
struct FakeHelper {
    path: PathBuf,
    seen: Arc<Mutex<Vec<String>>>,
}

impl FakeHelper {
    fn start(dir: &Path, reply: tunel_wg_helper::Reply) -> Self {
        // Short, because a unix socket path is capped near 108 bytes and a
        // temp directory has already spent some of that.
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

/// A daemon state with a real registry file, a helper socket path, and the
/// revoked-id broadcast a connection would be watching.
fn app_for(dir: &Path, wg_helper_socket: PathBuf) -> tunneld::App {
    let (cp_tx, _cp_rx) = tokio::sync::mpsc::channel(16);
    let (updater_tx, _updater_rx) = tokio::sync::mpsc::channel(16);
    tunneld::App {
        hub: tokio::sync::Mutex::new(tunneld::hub::Hub::new(16)),
        keys: Keys::generate(),
        registry_path: dir.join("registry.json"),
        cp_tx,
        updater_tx,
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

/// Enrols a device and, when `ip` is given, records it as having connected
/// from that tunnel address — which is what makes it revocable at all.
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

/// The exact bytes a phone signs to revoke `target`, and the signature over
/// them — the two values `session.rs` hands to `revoke::run` verbatim.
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

/// **The operator's decision, and the one refusal that is not one.**
///
/// `unknown-address` means the live interface holds no peer for this record's
/// address: the helper removed it on an earlier attempt, or a desk
/// `wg-revoke` did. The peer step is therefore positively done, so the run
/// carries on to the identity removal and the socket close and answers with no
/// peer key. Refusing there would leave a row the operator could never clear
/// from their phone — the partial removal that was ruled out.
///
/// Mutation: in `revoke.rs`, delete the `unknown-address` branch so that word
/// returns `HelperSaid` like every other. Run by hand: this test fails on the
/// outcome, and nothing else in the suite notices.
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

/// The whole act, end to end: the helper removes a peer and names it, the
/// identity goes, and the sockets are told.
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

/// The request the helper receives is the one it can act on: the **target** in
/// `device_id`, that target's tunnel address, and the **requester's** signing
/// key — two different devices, which is what a revoke is.
///
/// Asserted through the helper's own parser and its own verifier rather than
/// by reading the JSON by eye. A test that checked the fields it wrote would
/// prove only that it agrees with itself; this one fails if the envelope this
/// daemon builds is not one the root process would accept.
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

    // The requester's record is still enrolled, so the helper's own membership
    // check answers yes — and its signature check accepts the whole envelope.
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

/// **The failure that must never be reported as success.** The device is off
/// the tunnel and its enrolment is still in the registry. Saying `ok` there
/// would leave the operator believing a removal that half happened.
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

    // A save replaces the file by renaming a fresh one over it, so a directory
    // nothing may create in is a registry nothing may write.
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

/// A phone must not be able to cut itself off. The row it is holding never
/// gets a control at all; this is the half that does not depend on the app.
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

/// A record that has never been seen since the tunnel address was recorded
/// names no peer. Removing its identity alone would read as a revoke and leave
/// a tunnel up, which is the partial the operator ruled out — so it is refused
/// here, and the phone shows a desk instruction instead of a slider.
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

/// One phone carrying two app identities holds one tunnel. Removing "its"
/// peer would cut off whichever enrolment was not being revoked, so the
/// ambiguity is refused rather than guessed at.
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

/// The helper is a desk install and outside the deploy bundle's allowlist, so
/// a server nobody has installed it on has a socket path nothing binds. That
/// is a refusal, and nothing is removed on the strength of it.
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

/// Every helper word except `unknown-address` stops the run, and travels
/// verbatim: its refusals are about the tunnel and this side's are about this
/// server, so translating one into the other would send the operator somewhere
/// useless.
///
/// The list is the helper's own constants, not copies of them, so a word it
/// renames is a word this test asks about under its new spelling.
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

// ---------------------------------------------------------------------------
// Where the helper is dialled. An override, not a requirement — the same rule
// `preview_socket` follows, and for the same reason: a deploy bundle carries
// binaries and static assets and never a config file, so a feature that needed
// a key would be one a phone-updated server could never gain.
// ---------------------------------------------------------------------------

/// A minimal, syntactically complete `tunneld.toml`, with `extra` above the
/// `[wg]` table — below it TOML reads a top-level key as `wg.<key>`, which is
/// a trap this project has already paid for once. The files behind the paths
/// are never created: `Config::load` only parses.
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

/// A config naming no helper socket gets the sibling of the control-plane
/// socket it already names — which is the path `install-wg-helper.sh` gives
/// the unit, and the only directory that works: it is what `tunneld.service`
/// grants `ReadWritePaths=` on.
///
/// Mutation: in `config.rs`, drop the `wg_helper_socket.is_none()` fill from
/// `Config::load`. Run by hand: this test fails with `None`, and the daemon it
/// describes would dial nothing on every server nobody edited by hand.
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

/// The key deserializes under its own name — the only thing that catches a
/// serde attribute typo, which every struct literal in this crate's tests
/// would happily compile past.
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

/// A `Config` assembled in code is never loaded, so the field is `None` and a
/// daemon reading it raw would dial nothing at all. `wg_helper_socket_path` is
/// the one derivation both paths go through.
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
