use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
use hkdf::Hkdf;
use p256::elliptic_curve::{sec1::ToSec1Point, Generate as _};
use sha2::Sha256;
use tunneld::push::{PushKind, PushPayload};

/// Fabricates a browser push subscription: a P-256 keypair (the subscriber's
/// encryption keys) plus a 16-byte auth secret, in the JSON shape a real
/// browser `pushSubscription` object would serialize to. Returns the JSON,
/// the subscriber's private key (kept only by the "receiver" side, i.e. this
/// test), and the raw auth secret.
fn fake_subscription(endpoint: &str) -> (String, p256::SecretKey, [u8; 16]) {
    let sub_priv = p256::SecretKey::generate();
    let ua_public = sub_priv.public_key().to_sec1_point(false);
    let p256dh = URL_SAFE.encode(ua_public.as_bytes());

    let mut auth_secret = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut auth_secret);
    let auth = URL_SAFE.encode(auth_secret);

    let sub_json = serde_json::json!({
        "endpoint": endpoint,
        "keys": { "p256dh": p256dh, "auth": auth }
    })
    .to_string();

    (sub_json, sub_priv, auth_secret)
}

/// Generates a fresh P-256 key and exports it as a PKCS8 PEM
/// (`-----BEGIN PRIVATE KEY-----`). `web-push`'s `VapidSignatureBuilder`
/// accepts either PKCS8 or SEC1; PKCS8 is used here because it always
/// carries the curve OID inline in a way both `web-push`'s parser and this
/// test's independent decrypt path agree on.
fn gen_vapid_pem() -> Vec<u8> {
    use p256::pkcs8::EncodePrivateKey;
    let key = p256::SecretKey::generate();
    key.to_pkcs8_pem(Default::default())
        .unwrap()
        .as_bytes()
        .to_vec()
}

/// Implements the RFC 8291 receiver side for an aes128gcm Web Push body:
/// parse the header (salt(16) || rs(4) || idlen(1) || keyid(idlen)), derive
/// the shared secret via ECDH(sub_priv, keyid), run it and the auth secret
/// through the two-stage HKDF from RFC 8291 §3.3/3.4 to get a CEK + nonce,
/// AES-128-GCM decrypt the single record, and strip the 0x02 padding
/// delimiter (and any trailing zero padding) to recover the plaintext.
fn decrypt_aes128gcm(
    content: &[u8],
    sub_priv: &p256::SecretKey,
    auth_secret: &[u8; 16],
) -> Vec<u8> {
    const HEADER_LEN: usize = 21; // salt(16) + rs(4) + idlen(1)
    assert!(
        content.len() > HEADER_LEN,
        "ciphertext too short for a header"
    );

    let salt = &content[0..16];
    let idlen = content[20] as usize;
    assert!(content.len() >= HEADER_LEN + idlen, "header truncated");
    let as_public_bytes = &content[HEADER_LEN..HEADER_LEN + idlen];
    let record = &content[HEADER_LEN + idlen..];

    let as_public = p256::PublicKey::from_sec1_bytes(as_public_bytes).expect("valid sender pubkey");
    let ecdh_secret =
        p256::ecdh::diffie_hellman(sub_priv.to_nonzero_scalar(), as_public.as_affine());

    let ua_public = sub_priv.public_key().to_sec1_point(false);
    let ua_public_bytes = ua_public.as_bytes();

    let mut info = Vec::with_capacity(14 + 65 + 65);
    info.extend_from_slice(b"WebPush: info\0");
    info.extend_from_slice(ua_public_bytes);
    info.extend_from_slice(as_public_bytes);

    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth_secret), ecdh_secret.raw_secret_bytes().as_slice())
        .expand(&info, &mut ikm)
        .expect("hkdf expand (ikm)");

    let mut cek = [0u8; 16];
    Hkdf::<Sha256>::new(Some(salt), &ikm)
        .expand(b"Content-Encoding: aes128gcm\0", &mut cek)
        .expect("hkdf expand (cek)");

    let mut nonce_bytes = [0u8; 12];
    Hkdf::<Sha256>::new(Some(salt), &ikm)
        .expand(b"Content-Encoding: nonce\0", &mut nonce_bytes)
        .expect("hkdf expand (nonce)");

    let cipher = Aes128Gcm::new_from_slice(&cek).expect("valid key length");
    let nonce = Nonce::from_slice(&nonce_bytes);
    let mut plain = cipher.decrypt(nonce, record).expect("aes-gcm decrypt");

    // Strip RFC 8188 padding: trailing 0x00 bytes, then the 0x02 "final
    // record" delimiter.
    while plain.last() == Some(&0) {
        plain.pop();
    }
    assert_eq!(plain.pop(), Some(0x02), "missing final-record delimiter");
    plain
}

// Proves tunneld emits a spec-compliant RFC 8291 push whose ciphertext the
// subscriber (and only the subscriber) can decrypt to the intended payload.
#[tokio::test]
async fn push_message_encrypts_payload_for_the_subscriber() {
    // 1. Fabricate a browser subscription (P-256 + 16-byte auth secret).
    let (sub_json, sub_priv, auth_secret) = fake_subscription("https://web.push.apple.com/push");
    // 2. Generate a VAPID key (PEM) as install.sh would.
    let vapid_pem = gen_vapid_pem();
    // 3. Build the message — the bytes `dispatch` builds, from the type that
    //    declares them, rather than a hand-written literal. This test carried
    //    an invented kind (`approval_pending`) for as long as it existed; no
    //    such notification is sent by anything, and nothing noticed, because
    //    neither side of this protocol named its words anywhere.
    let payload = PushPayload::of(PushKind::ApprovalRequested).to_json();
    let payload = payload.as_bytes();
    let msg = tunneld::push::build_message(&sub_json, &vapid_pem, payload).unwrap();
    // 4. Decrypt the aes128gcm body with the subscriber's private key.
    let body = msg.payload.as_ref().expect("has body");
    assert_eq!(body.content_encoding, web_push::ContentEncoding::Aes128Gcm);
    let plain = decrypt_aes128gcm(&body.content, &sub_priv, &auth_secret);
    assert_eq!(plain, payload);

    // Also confirm VAPID signed the request (Authorization header present).
    assert!(body
        .crypto_headers
        .iter()
        .any(|(k, v)| *k == "Authorization" && v.starts_with("vapid ")));

    let authorization = body
        .crypto_headers
        .iter()
        .find_map(|(key, value)| (*key == "Authorization").then_some(value.as_str()))
        .expect("VAPID Authorization header");
    let mut vapid = authorization
        .strip_prefix("vapid ")
        .expect("vapid Authorization scheme")
        .split(", ")
        .map(|part| part.split_once('=').expect("VAPID parameter"));
    let (token_name, token) = vapid.next().expect("VAPID token");
    let (key_name, advertised_key) = vapid.next().expect("VAPID public key");
    assert_eq!((token_name, key_name), ("t", "k"));
    assert!(
        vapid.next().is_none(),
        "only VAPID token and key are present"
    );

    let segments = token.split('.').collect::<Vec<_>>();
    assert_eq!(segments.len(), 3, "VAPID token is a compact JWT");
    assert!(segments.iter().all(|segment| !segment.is_empty()));
    assert!(
        segments.iter().all(|segment| !segment.contains('=')),
        "VAPID JWT segments use unpadded base64url"
    );
    let header: serde_json::Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(segments[0])
            .expect("base64url JWT header"),
    )
    .expect("JSON JWT header");
    assert_eq!(header["alg"], "ES256");
    let claims: serde_json::Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(segments[1])
            .expect("base64url JWT claims"),
    )
    .expect("JSON JWT claims");
    assert_eq!(header, serde_json::json!({"alg": "ES256", "typ": "JWT"}));
    assert_eq!(
        claims
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["aud", "exp", "iat", "nbf", "sub"]
    );
    assert_eq!(claims["aud"], "https://web.push.apple.com");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after epoch")
        .as_secs();
    let expiration = claims["exp"].as_u64().expect("numeric VAPID expiration");
    assert!(expiration > now, "VAPID token is still valid");
    assert!(
        expiration <= now + 12 * 60 * 60 + 5,
        "VAPID token does not exceed the twelve-hour lifetime"
    );

    use p256::ecdsa::signature::Verifier as _;
    use p256::pkcs8::DecodePrivateKey as _;
    let configured_key =
        p256::SecretKey::from_pkcs8_pem(std::str::from_utf8(&vapid_pem).expect("PEM is UTF-8"))
            .expect("configured VAPID key");
    let expected_public = configured_key.public_key().to_sec1_point(false);
    assert_eq!(
        URL_SAFE_NO_PAD
            .decode(advertised_key)
            .expect("base64url VAPID public key"),
        expected_public.as_bytes(),
        "VAPID advertises the configured uncompressed P-256 key"
    );
    let signature_bytes = URL_SAFE_NO_PAD
        .decode(segments[2])
        .expect("base64url JWT signature");
    assert_eq!(signature_bytes.len(), 64, "raw ES256 signature is 64 bytes");
    let signature =
        p256::ecdsa::Signature::from_slice(&signature_bytes).expect("64-byte ES256 signature");
    p256::ecdsa::VerifyingKey::from(configured_key.public_key())
        .verify(
            format!("{}.{}", segments[0], segments[1]).as_bytes(),
            &signature,
        )
        .expect("VAPID JWT is signed by the configured P-256 key");
    // Verify with the independent system implementation as well as RustCrypto.
    use p256::pkcs8::EncodePublicKey as _;
    let dir = tempfile::tempdir().unwrap();
    let public = dir.path().join("public.pem");
    let signed = dir.path().join("signed.txt");
    let der = dir.path().join("signature.der");
    std::fs::write(
        &public,
        configured_key
            .public_key()
            .to_public_key_pem(Default::default())
            .unwrap(),
    )
    .unwrap();
    std::fs::write(&signed, format!("{}.{}", segments[0], segments[1])).unwrap();
    std::fs::write(&der, signature.to_der().as_bytes()).unwrap();
    let verified = std::process::Command::new("openssl")
        .args(["dgst", "-sha256", "-verify"])
        .arg(public)
        .arg("-signature")
        .arg(der)
        .arg(signed)
        .output()
        .unwrap();
    assert!(
        verified.status.success(),
        "OpenSSL verification: {verified:?}"
    );
}

/// Builds an `App` with no live listeners — just the pieces `push::targets_for`
/// and `push::dispatch` read: a registry file backed by a real temp directory
/// (both live and reload from disk within a test, the way the daemon does),
/// and a VAPID key placeholder these tests never parse, since none of them
/// exercise `build_message`. The returned `TempDir` must be kept alive by the
/// caller for as long as `app.registry_path` is read.
fn app_for_test() -> (tunneld::App, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let (cp_tx, _cp_rx) = tokio::sync::mpsc::channel(1024);
    let (updater_tx, _updater_rx) = tokio::sync::mpsc::channel(1024);
    let app = tunneld::App {
        hub: tokio::sync::Mutex::new(tunneld::hub::Hub::new(64)),
        keys: proto::identity::Keys::generate(),
        registry_path: dir.path().join("registry.json"),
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
        wg_helper_socket: dir.path().join("wg-helper.sock"),
        admin_socket: dir.path().join("admin.sock"),
        tunel_origin: "https://10.7.0.1:8443".to_string(),
        relays: tunneld::app_relay::AppRelays::for_test(21640..=21649),
        revoked: tokio::sync::broadcast::channel(8).0,
        test_tunnel_address_base: None,
        pairing: Default::default(),
        nonces: std::sync::Arc::new(
            proto::freshness::NonceLog::open(
                &dir.path().join("registry.json.nonces"),
                proto::freshness::FRESHNESS_WINDOW_MS,
            )
            .unwrap(),
        ),
    };
    (app, dir)
}

/// Enrols a device with a real push subscription and returns its id. The key
/// material is derived from `name`, the same way `enrol` in `tests/registry.rs`
/// does it, so two names are two devices.
fn enrol_with_push(app: &tunneld::App, name: &str) -> String {
    let seed = name
        .bytes()
        .fold(17u8, |a, b| a.wrapping_mul(31).wrapping_add(b));
    let mut reg = tunneld::registry::Registry::load_or_create(&app.registry_path).unwrap();
    let device = reg
        .enroll(name, &[seed; 32], &hex::encode([seed ^ 0x5a; 32]))
        .unwrap();
    reg.set_push_subscription(
        &device.device_id,
        &format!(r#"{{"endpoint":"https://web.push.apple.com/{name}"}}"#),
    )
    .unwrap();
    device.device_id
}

/// The opt-in is per session: a device that never asked about `m1` must not
/// be a target for a notification about `m1`, even though it holds a live
/// push subscription and would be woken for a broadcast.
#[tokio::test]
async fn a_notification_reaches_only_the_devices_that_asked_about_that_session() {
    let (app, dir) = app_for_test();
    let a = enrol_with_push(&app, "phone-a");
    let b = enrol_with_push(&app, "phone-b");
    {
        let mut reg = tunneld::registry::Registry::load_or_create(&app.registry_path).unwrap();
        reg.set_notify(&a, "m1", true).unwrap();
    }
    let targets = tunneld::push::targets_for(
        &app,
        tunneld::push::NotifyScope {
            device_id: None,
            model_id: Some("m1".into()),
        },
    );
    assert_eq!(
        targets.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        vec![&a]
    );
    assert!(!targets.iter().any(|(id, _)| id == &b));
    let _ = dir;
}

/// A notification about nothing in particular — the trace path failing, say —
/// still reaches every subscribed device. Per-session opt-in narrows the
/// per-session alerts, not the ones about the server itself.
#[tokio::test]
async fn a_notification_with_no_model_still_reaches_everyone_subscribed() {
    let (app, _dir) = app_for_test();
    let a = enrol_with_push(&app, "phone-a");
    let b = enrol_with_push(&app, "phone-b");
    let targets = tunneld::push::targets_for(&app, tunneld::push::NotifyScope::default());
    assert_eq!(targets.len(), 2);
    let _ = (a, b);
}

/// A notification addressed to one specific device (a direct reply to that
/// device's own action, not a session alert) is not subject to opt-in at
/// all — the explicit `device_id` wins outright, even for a device that
/// opted into nothing.
#[tokio::test]
async fn a_notification_addressed_to_one_device_ignores_the_opt_in() {
    let (app, _dir) = app_for_test();
    let a = enrol_with_push(&app, "phone-a");
    // `a` has never called `set_notify`, so it is opted into nothing.
    let targets = tunneld::push::targets_for(
        &app,
        tunneld::push::NotifyScope {
            device_id: Some(a.clone()),
            model_id: Some("m1".into()),
        },
    );
    assert_eq!(
        targets.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        vec![&a]
    );
}

/// `notify_from_cp` is the exact function `cplink::handle_cp`'s `Notify` arm
/// spawns — not a hand-written duplicate of what it does — so calling it
/// directly here proves the real wiring from a `CpToTun::Notify`'s two
/// `Option<String>` fields onto `push::dispatch`, without needing to await a
/// detached `tokio::spawn`.
///
/// `app_for_test`'s VAPID key is a placeholder, not real PEM, so `dispatch`
/// reaches every target it selects but fails to *build* a message for each
/// of them (never touches the network). That build failure still records a
/// `push_failures` bump against the device it was attempted for, which is
/// exactly the observable this test needs: "was this device a target" is
/// visible without needing a real send to succeed or fail.
///
/// This is the regression a review caught once already: the two
/// `Option<String>` arguments swapped at this exact call site, which
/// compiled clean and passed the whole suite, because nothing about the
/// types said which was which. `NotifyScope`'s named fields make that
/// specific swap harder to introduce by accident; this test is what
/// actually catches it if it happens anyway.
#[tokio::test]
async fn a_notification_via_cplink_is_scoped_by_the_field_it_should_be() {
    let (app, _dir) = app_for_test();
    let app = std::sync::Arc::new(app);
    let a = enrol_with_push(&app, "phone-a");
    let b = enrol_with_push(&app, "phone-b");
    {
        let mut reg = tunneld::registry::Registry::load_or_create(&app.registry_path).unwrap();
        reg.set_notify(&a, "m1", true).unwrap();
    }

    tunneld::cplink::notify_from_cp(
        app.clone(),
        None,
        Some("m1".to_string()),
        "test".to_string(),
    )
    .await;

    let reg = tunneld::registry::Registry::load_or_create(&app.registry_path).unwrap();
    assert_eq!(
        reg.push_failures(&a),
        1,
        "the device that opted into m1 must have been attempted"
    );
    assert_eq!(
        reg.push_failures(&b),
        0,
        "a device that did not opt into m1 must not have been attempted"
    );
}

/// A deploy card is about the server, so its wake-up is attempted for every
/// subscribed device, whatever sessions each opted into. The endpoints are
/// fake, so each attempt shows up as a recorded failure.
#[tokio::test]
async fn a_deploy_card_wakes_every_subscribed_device() {
    let (app, _dir) = app_for_test();
    let app = std::sync::Arc::new(app);
    let a = enrol_with_push(&app, "phone-a");
    let b = enrol_with_push(&app, "phone-b");
    {
        let mut reg = tunneld::registry::Registry::load_or_create(&app.registry_path).unwrap();
        reg.set_notify(&a, "m1", true).unwrap();
    }

    tunneld::cardlink::notify_deploy_card(app.clone()).await;

    let reg = tunneld::registry::Registry::load_or_create(&app.registry_path).unwrap();
    assert_eq!(
        reg.push_failures(&a),
        1,
        "phone-a was not woken for the card"
    );
    assert_eq!(
        reg.push_failures(&b),
        1,
        "phone-b, which opted into nothing, was not woken"
    );
}

// ------------------------------------------------------- the payload itself

/// The bytes, whole and literal.
///
/// Written out here rather than composed from `PushKind::as_wire`, because a
/// test that builds the expectation from the same expression as the value is
/// asserting that a function equals itself. What is on trial is that the
/// service worker's reader — which knows only these bytes — still finds what
/// it looks for. `pwa/test/sw.test.ts` carries the same three literals from
/// the other side.
#[test]
fn a_wake_up_is_one_field_and_these_exact_bytes() {
    assert_eq!(
        PushPayload::of(PushKind::ResidentExited).to_json(),
        r#"{"kind":"resident_exited"}"#
    );
    assert_eq!(
        PushPayload::of(PushKind::ApprovalRequested).to_json(),
        r#"{"kind":"approval_requested"}"#
    );
    assert_eq!(
        PushPayload::of(PushKind::TraceStoreFailed).to_json(),
        r#"{"kind":"trace_store_failed"}"#
    );
    assert_eq!(
        PushPayload::of(PushKind::DeployRequested).to_json(),
        r#"{"kind":"deploy_requested"}"#
    );
}

/// The vocabulary is closed here and nowhere else, so `PushKind::ALL` has to
/// be the whole list: everything that walks the kinds walks it, including the
/// lookup a wake-up's word goes through, so a variant missing from it is a
/// kind this daemon cannot recognise in its own protocol.
///
/// The match below has no catch-all on purpose. A fourth variant added to
/// `PushKind` without being added to `ALL` makes this test fail **to
/// compile** — the same device `lifecycle::next` uses so that a seventh
/// resident state cannot be introduced silently. An earlier version of this
/// test asserted `ALL.len() == 3` instead, and a mutation proved that says
/// nothing at all: the length of a fixed-size array does not move when a
/// variant is added beside it.
#[test]
fn the_kinds_are_a_closed_list_and_each_word_names_its_own() {
    fn is_listed(kind: PushKind) -> bool {
        match kind {
            PushKind::ResidentExited
            | PushKind::ApprovalRequested
            | PushKind::TraceStoreFailed
            | PushKind::DeployRequested
            | PushKind::RootRequested => PushKind::ALL.contains(&kind),
        }
    }
    for kind in [
        PushKind::ResidentExited,
        PushKind::ApprovalRequested,
        PushKind::TraceStoreFailed,
        PushKind::DeployRequested,
        PushKind::RootRequested,
    ] {
        assert!(is_listed(kind), "{kind:?} is not in PushKind::ALL");
    }
    for kind in PushKind::ALL {
        assert_eq!(
            PushKind::from_wire(kind.as_wire()),
            Some(kind),
            "{} did not read back as itself",
            kind.as_wire()
        );
    }
}

/// The kind arrives here as a free string over the internal link, minted in a
/// different binary. A word this one does not name is a newer control plane,
/// and the wake-up still has to go: a notification withheld is a phone silent
/// about work it was asked to watch, which is the failure shape with no
/// symptom.
#[test]
fn a_kind_this_daemon_does_not_name_is_still_sent_unchanged() {
    assert_eq!(PushKind::from_wire("resident_disappeared"), None);
    assert_eq!(
        PushPayload::for_word("resident_disappeared").to_json(),
        r#"{"kind":"resident_disappeared"}"#
    );
}

/// Reading a payload back is the service worker's job, not this daemon's, so
/// what this asserts is the rule the worker's own parser follows: `kind` is
/// required and must be a string, and anything else in the object is
/// tolerated. Leniency about fields nobody asked for is what lets this
/// protocol grow without a version bump; strictness about the one field is
/// because it is the entire payload.
#[test]
fn a_payload_needs_a_kind_and_tolerates_anything_beside_it() {
    let round_tripped =
        PushPayload::from_json(&PushPayload::of(PushKind::TraceStoreFailed).to_json())
            .expect("what this daemon writes, it can read");
    assert_eq!(round_tripped, PushPayload::of(PushKind::TraceStoreFailed));

    assert!(
        PushPayload::from_json(r#"{"kind":"resident_exited","seen_at":17}"#).is_ok(),
        "a field this reader does not know must not cost the wake-up"
    );
    for refused in [
        r#"{}"#,                  // no kind at all
        r#"{"kind":5}"#,          // present, wrongly typed
        r#"{"kind":null}"#,       // a null is not an older sender
        r#"{"kind":["a"]}"#,      // nor is a list
        r#"["resident_exited"]"#, // nor is the word on its own
    ] {
        assert!(
            PushPayload::from_json(refused).is_err(),
            "{refused} was read as a wake-up"
        );
    }
}

/// A root card is about this computer, so its wake-up is attempted for every
/// subscribed device, as a deploy card's is.
#[tokio::test]
async fn a_root_card_wakes_every_subscribed_device() {
    let (app, _dir) = app_for_test();
    let app = std::sync::Arc::new(app);
    let a = enrol_with_push(&app, "phone-a");
    tunneld::cardlink::notify_root_card(app.clone()).await;
    let reg = tunneld::registry::Registry::load_or_create(&app.registry_path).unwrap();
    assert_eq!(reg.push_failures(&a), 1, "phone-a was not woken");
    assert_eq!(
        tunneld::push::PushPayload::of(tunneld::push::PushKind::RootRequested).to_json(),
        r#"{"kind":"root_requested"}"#
    );
}
