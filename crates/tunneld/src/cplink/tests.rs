use super::*;
use std::collections::HashMap;
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex;

/// Minimal `App` for driving `handle_cp` and `run_unix` without a whole
/// daemon around them — mirrors `cardlink.rs`'s own `app_for_test`.
fn app_for_test() -> Arc<App> {
    let dir = tempfile::tempdir().unwrap();
    app_rooted_at(dir.path())
}

/// `app_for_test` for a test that needs the registry file to outlive the
/// constructor. `app_for_test`'s temporary directory is removed as it
/// returns, so the `App` it hands back has a `registry_path` under a
/// directory that no longer exists — fine for everything that never opens
/// it, and useless for anything that does.
/// A nonce log under the test's own directory. Fresh per `App`, so no test
/// here can spend a nonce another one is about to use.
fn nonce_log(dir: &std::path::Path) -> std::sync::Arc<proto::freshness::NonceLog> {
    std::sync::Arc::new(
        proto::freshness::NonceLog::open(
            &dir.join("registry.json.nonces"),
            proto::freshness::FRESHNESS_WINDOW_MS,
        )
        .expect("a nonce log opens"),
    )
}

fn app_rooted_at(dir: &std::path::Path) -> Arc<App> {
    let (cp_tx, _cp_rx) = mpsc::channel(1024);
    let (updater_tx, _updater_rx) = mpsc::channel(1024);
    Arc::new(App {
        hub: Mutex::new(crate::hub::Hub::new(64)),
        keys: proto::identity::Keys::generate(),
        registry_path: dir.join("registry.json"),
        cp_tx,
        updater_tx,
        direct: Mutex::new(HashMap::new()),
        dictation_direct: Mutex::new(HashMap::new()),
        answers: Default::default(),
        wg: crate::config::WgParams {
            server_pub: String::new(),
            endpoint: String::new(),
            subnet_base: "10.7.0".to_string(),
            dns: None,
        },
        vapid_pem: b"test-vapid-key-placeholder".to_vec(),
        registry_lock: Mutex::new(()),
        handshake_timeout: std::time::Duration::from_secs(10),
        refusals: crate::app::RecentRefusals::default(),
        cp_link_refusals: std::sync::atomic::AtomicU64::new(0),
        previews: crate::preview::TokenStore::default(),
        dictation: crate::dictation::DictationIngressStore::default(),
        wg_helper_socket: dir.join("wg-helper.sock"),
        admin_socket: dir.join("admin.sock"),
        tunel_origin: "https://10.7.0.1:8443".to_string(),
        relays: crate::app_relay::AppRelays::for_test(21640..=21649),
        revoked: tokio::sync::broadcast::channel(8).0,
        test_tunnel_address_base: None,
        pairing: Default::default(),
        nonces: nonce_log(dir),
    })
}

fn frame(text: &str) -> proto::frame::Frame {
    proto::frame::Frame {
        v: proto::frame::PROTO_V,
        channel: "control".to_string(),
        model_id: Some("m1".to_string()),
        seq: 0,
        ts: 7,
        kind: "file_window".to_string(),
        content_type: "application/json".to_string(),
        body: Some(serde_json::json!({ "text": text })),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// `frame` with an explicit `channel`, so a test can pin exactly whether
/// a frame's own channel field agrees with an outer one — necessary for
/// telling apart "this arm checks the value" from "this arm checks
/// equality," which `frame`'s always-`"control"` default cannot do.
fn frame_on(channel: &str, text: &str) -> proto::frame::Frame {
    let mut f = frame(text);
    f.channel = channel.to_string();
    f
}

/// Both halves of "per-device" in one test, because each alone passes an
/// implementation that is wrong in the other direction: an arm that sends
/// nothing at all satisfies "the other device heard nothing", and an arm
/// that sends to every device in the map satisfies "the named device heard
/// it". Only the pair says the frame went where it was addressed.
///
/// This is what makes `Direct` worth having over `Deliver`. `Deliver` is
/// broadcast by the hub to every device subscribed to `control`, so a file
/// window answered that way would cross the link of every other enrolled
/// phone.
/// An app answer goes to the connection whose open carried the nonce,
/// with the origin built from this daemon's own, and to nobody else of the
/// same device.
#[tokio::test]
async fn an_app_answer_reaches_the_connection_that_opened_it() {
    let app = app_for_test();
    let (opener_tx, mut opener_rx) = mpsc::channel(4);
    let (newest_tx, mut newest_rx) = mpsc::channel(4);
    app.direct.lock().await.insert("phone".into(), newest_tx);
    let mut open = proto::link::TunToCp::OpenApp {
        device_id: "phone".into(),
        conn: 4,
        frame: {
            let mut f = frame("open");
            f.kind = "open_app".into();
            f.body = Some(serde_json::json!({"payload": "{\"nonce\":\"n1\"}", "sig": "x"}));
            f
        },
        tunel_origin: "https://10.7.0.1:8443".into(),
    };
    app.answers.stamp(&mut open, 4, &opener_tx).await;

    handle_cp(
        &app,
        CpToTun::AppReady {
            device_id: "phone".into(),
            conn: 4,
            nonce: Some("n1".into()),
            model_id: "m1".into(),
            path: "site".into(),
            name: "Notes".into(),
            port: 21640,
            started: true,
        },
    )
    .await;

    let Ok(ServerMsg::Frame { frame }) = opener_rx.try_recv() else {
        panic!("the opening connection was sent no app_ready");
    };
    assert_eq!(frame.kind, proto::payload::APP_READY);
    let body = frame.body.unwrap();
    assert_eq!(body["origin"], "https://10.7.0.1:21640");
    assert_eq!(body["started"], true);
    assert_eq!(body["nonce"], "n1");
    assert!(
        newest_rx.try_recv().is_err(),
        "the answer was also handed to the device's newest connection"
    );
}

#[tokio::test]
async fn an_app_refusal_carries_its_word_and_an_unrouted_one_reaches_nobody() {
    let app = app_for_test();
    let (opener_tx, mut opener_rx) = mpsc::channel(4);
    let (newest_tx, mut newest_rx) = mpsc::channel(4);
    app.direct.lock().await.insert("phone".into(), newest_tx);
    let refusal = |nonce: &str| CpToTun::AppRefused {
        device_id: "phone".into(),
        conn: 4,
        nonce: Some(nonce.into()),
        model_id: "m1".into(),
        path: "site".into(),
        reason: proto::app::AppRefusal::BadManifest,
        detail: Some("command is empty".into()),
    };
    // No open was stamped for this nonce: nobody asked, so nobody hears it.
    handle_cp(&app, refusal("unasked")).await;
    assert!(opener_rx.try_recv().is_err() && newest_rx.try_recv().is_err());

    let mut open = proto::link::TunToCp::OpenApp {
        device_id: "phone".into(),
        conn: 4,
        frame: {
            let mut f = frame("open");
            f.kind = "open_app".into();
            f.body = Some(serde_json::json!({"payload": "{\"nonce\":\"n2\"}", "sig": "x"}));
            f
        },
        tunel_origin: "https://10.7.0.1:8443".into(),
    };
    app.answers.stamp(&mut open, 4, &opener_tx).await;
    handle_cp(&app, refusal("n2")).await;
    let Ok(ServerMsg::Frame { frame }) = opener_rx.try_recv() else {
        panic!("the opening connection was sent no app_refused");
    };
    assert_eq!(frame.kind, proto::payload::APP_REFUSED);
    let body = frame.body.unwrap();
    assert_eq!(body["reason"], "bad-manifest");
    assert_eq!(body["detail"], "command is empty");
    assert!(newest_rx.try_recv().is_err());
}

#[tokio::test]
async fn a_direct_frame_reaches_the_device_it_names_and_no_other() {
    let (asked_tx, mut asked_rx) = mpsc::channel(4);
    let (other_tx, mut other_rx) = mpsc::channel(4);
    let direct = Mutex::new(HashMap::from([
        ("asked".to_string(), asked_tx),
        ("other".to_string(), other_tx),
    ]));

    deliver_direct(
        &direct,
        &Mutex::new(HashMap::new()),
        &crate::answers::AnswerRoutes::default(),
        "asked",
        frame("the window"),
    )
    .await;

    match asked_rx.try_recv() {
        Ok(ServerMsg::Frame { frame }) => assert_eq!(
            frame.body.unwrap()["text"],
            "the window",
            "the addressed device was sent a different frame"
        ),
        other => panic!(
            "the device that asked was sent {other:?} instead of the frame \
             addressed to it"
        ),
    }
    assert!(
        other_rx.try_recv().is_err(),
        "a device that asked for nothing was sent this device's answer; \
         `Direct` is being routed as a broadcast"
    );
}

/// A device that is not in the map is not an error and not a panic: it is
/// a phone that disconnected between asking and being answered, which is
/// ordinary. The assertion is that the answer is not handed to whoever
/// happens to be connected instead.
#[tokio::test]
async fn a_direct_frame_for_an_absent_device_reaches_nobody() {
    let (present_tx, mut present_rx) = mpsc::channel(4);
    let direct = Mutex::new(HashMap::from([("present".to_string(), present_tx)]));

    deliver_direct(
        &direct,
        &Mutex::new(HashMap::new()),
        &crate::answers::AnswerRoutes::default(),
        "gone",
        frame("the window"),
    )
    .await;

    assert!(
        present_rx.try_recv().is_err(),
        "an answer addressed to a device that is not connected was given \
         to one that is"
    );
}

/// A device can have the installed app and a Safari tab connected at the
/// same time. The request-scoped route must beat the device's newest
/// connection, or that other page discards a final it never requested and
/// the speaking page waits until its local deadline.
#[tokio::test]
async fn a_dictation_final_returns_to_the_connection_that_began_it() {
    let (asking_tx, mut asking_rx) = mpsc::channel(4);
    let (newest_tx, mut newest_rx) = mpsc::channel(4);
    let direct = Mutex::new(HashMap::from([("phone".to_string(), newest_tx)]));
    let dictation_direct = Mutex::new(HashMap::from([(
        ("phone".to_string(), "request-1".to_string()),
        asking_tx,
    )]));
    let mut final_frame = frame("authoritative words");
    final_frame.kind = proto::dictation::DICTATION_FINAL.to_string();
    final_frame.body = Some(serde_json::json!({
        "model_id": "m1",
        "request_id": "request-1",
        "revision": 2,
        "text": "authoritative words",
    }));

    deliver_direct(
        &direct,
        &dictation_direct,
        &crate::answers::AnswerRoutes::default(),
        "phone",
        final_frame,
    )
    .await;

    assert!(matches!(asking_rx.try_recv(), Ok(ServerMsg::Frame { .. })));
    assert!(
        newest_rx.try_recv().is_err(),
        "the final was handed to a different connection for the same device"
    );
    assert!(
        dictation_direct.lock().await.is_empty(),
        "a terminal result left its request route behind"
    );
}

#[tokio::test]
async fn a_dictation_result_without_its_origin_does_not_fall_back_to_another_tab() {
    let (newest_tx, mut newest_rx) = mpsc::channel(4);
    let direct = Mutex::new(HashMap::from([("phone".to_string(), newest_tx)]));
    let dictation_direct = Mutex::new(HashMap::new());
    let mut partial = frame("provisional words");
    partial.kind = proto::dictation::DICTATION_PARTIAL.to_string();
    partial.body = Some(serde_json::json!({
        "model_id": "m1",
        "request_id": "gone",
        "revision": 1,
        "text": "provisional words",
        "audio_through_ms": 2000,
    }));

    deliver_direct(
        &direct,
        &dictation_direct,
        &crate::answers::AnswerRoutes::default(),
        "phone",
        partial,
    )
    .await;

    assert!(
        newest_rx.try_recv().is_err(),
        "an orphaned dictation result leaked to the device's other connection"
    );
}

/// A minted preview reaches the device the control plane named, as a
/// `preview_ready` carrying the token — and reaches no other device.
///
/// Both halves for `a_direct_frame_reaches_the_device_it_names_and_no_other`'s
/// reason, and it matters more here: what is being routed is a capability.
/// A URL delivered to the wrong phone is that phone able to read a file in
/// a resident's working directory, on a plain GET, with no session.
#[tokio::test]
async fn a_minted_preview_reaches_the_device_it_was_minted_for_and_no_other() {
    let app = app_for_test();
    let (asked_tx, mut asked_rx) = mpsc::channel(4);
    let (other_tx, mut other_rx) = mpsc::channel(4);
    app.direct.lock().await.extend([
        ("asked".to_string(), asked_tx),
        ("other".to_string(), other_tx),
    ]);

    handle_cp(
        &app,
        CpToTun::PreviewMinted {
            device_id: "asked".to_string(),
            model_id: "m1".to_string(),
            token: "abc123".to_string(),
            kind: "pdf".to_string(),
            nonce: Some("p-1".to_string()),
            native: None,
        },
    )
    .await;

    match asked_rx.try_recv() {
        Ok(ServerMsg::Frame { frame }) => {
            assert_eq!(frame.kind, proto::payload::PREVIEW_READY);
            assert_eq!(frame.channel, "control");
            assert_eq!(frame.seq, 0, "a frame nothing stored claimed a sequence");
            let body = frame.body.expect("a preview_ready with no body");
            assert_eq!(body["token"], "abc123");
            assert_eq!(body["kind"], "pdf");
            assert_eq!(body["model_id"], "m1");
            assert_eq!(body["nonce"], "p-1");
        }
        other => panic!("the device that asked was sent {other:?}"),
    }
    assert!(
        other_rx.try_recv().is_err(),
        "another phone was handed a capability for a file it did not ask about"
    );
}

/// An older control plane still writes `scripts` on a mint, and its PDF
/// previews must still reach the phone. A line this link cannot parse is
/// dropped with a warning, and a dropped mint is the ten-second silence a
/// preview failure already cannot explain — so this is the deploy window's
/// shape, where `tunneld` has been restarted and `tunel-cp` has not.
#[tokio::test]
async fn a_mint_from_a_control_plane_that_still_writes_scripts_still_sends() {
    let app = app_for_test();
    let (asked_tx, mut asked_rx) = mpsc::channel(4);
    app.direct
        .lock()
        .await
        .insert("asked".to_string(), asked_tx);

    // Built by adding the field to what this build writes, so the literal
    // cannot drift away from the real shape of a line.
    let mut line = serde_json::to_value(CpToTun::PreviewMinted {
        device_id: "asked".to_string(),
        model_id: "m1".to_string(),
        token: "abc123".to_string(),
        kind: "pdf".to_string(),
        nonce: None,
        native: None,
    })
    .expect("a mint serializes");
    line.as_object_mut()
        .expect("a mint is an object")
        .insert("scripts".to_string(), serde_json::json!(false));

    let older: CpToTun = serde_json::from_value(line).expect("an older mint must still parse");
    handle_cp(&app, older).await;

    match asked_rx.try_recv() {
        Ok(ServerMsg::Frame { frame }) => {
            let body = frame.body.expect("a preview_ready with no body");
            assert_eq!(body["token"], "abc123");
            assert_eq!(body["kind"], "pdf");
            assert!(
                body.get("scripts").is_none(),
                "a preview_ready carried a field nothing reads: {body}"
            );
        }
        other => panic!("the mint was dropped instead of sent: {other:?}"),
    }
}

/// A mint of any kind but `pdf` is one the phone refuses and no route serves,
/// so no frame is built for it, and the refusal is counted. An older control
/// plane minting a page is where this comes from.
#[tokio::test]
async fn a_minted_preview_of_kind_html_is_refused_rather_than_sent() {
    let app = app_for_test();
    let (asked_tx, mut asked_rx) = mpsc::channel(4);
    app.direct
        .lock()
        .await
        .insert("asked".to_string(), asked_tx);

    handle_cp(
        &app,
        CpToTun::PreviewMinted {
            device_id: "asked".to_string(),
            model_id: "m1".to_string(),
            token: "abc123".to_string(),
            kind: "html".to_string(),
            nonce: None,
            native: None,
        },
    )
    .await;

    assert!(
        asked_rx.try_recv().is_err(),
        "a phone was told about a preview of a kind nothing serves"
    );
    assert_eq!(
        app.cp_link_refusals
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

/// A mint naming no token builds `preview/` — a URL for something else
/// entirely — so no frame is built at all, and the refusal is counted like
/// every other thing this link would not carry.
#[tokio::test]
async fn a_minted_preview_with_no_token_is_refused_rather_than_sent() {
    let app = app_for_test();
    let (asked_tx, mut asked_rx) = mpsc::channel(4);
    app.direct
        .lock()
        .await
        .insert("asked".to_string(), asked_tx);

    handle_cp(
        &app,
        CpToTun::PreviewMinted {
            device_id: "asked".to_string(),
            model_id: "m1".to_string(),
            token: String::new(),
            kind: "pdf".to_string(),
            nonce: None,
            native: None,
        },
    )
    .await;

    assert!(
        asked_rx.try_recv().is_err(),
        "a phone was told about a capability it cannot redeem"
    );
    assert_eq!(
        app.cp_link_refusals
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

/// Property: every fenced refusal bumps `App::cp_link_refusals`, and an
/// ordinary message that passes the fence does not. This is the counter
/// a review asked for: nothing today carries a fenced refusal
/// into a trace the operator's phone can read (see the field's own doc
/// comment for why), but this at least makes it observable to a test —
/// and, since the field is `pub`, to any future operational check —
/// rather than existing only as a log line nothing counts.
///
/// Mutation: delete the `note_cp_link_refusal(app)` call from the
/// `Deliver` arm's channel-value check — the counter stays at 0 after
/// the forged message, and the first assertion fails.
#[tokio::test]
async fn a_fenced_refusal_increments_the_counter_and_an_ordinary_message_does_not() {
    let app = app_for_test();
    assert_eq!(
        app.cp_link_refusals
            .load(std::sync::atomic::Ordering::Relaxed),
        0,
        "a fresh App already has fenced refusals counted"
    );

    handle_cp(
        &app,
        CpToTun::Deliver {
            channel: UPDATE.to_string(),
            frame: frame_on(UPDATE, "a deploy card"),
        },
    )
    .await;
    assert_eq!(
        app.cp_link_refusals
            .load(std::sync::atomic::Ordering::Relaxed),
        1,
        "a Deliver naming the update channel did not increment the refusal counter"
    );

    handle_cp(
        &app,
        CpToTun::Deliver {
            channel: "control".to_string(),
            frame: frame("ordinary deliver"),
        },
    )
    .await;
    assert_eq!(
        app.cp_link_refusals
            .load(std::sync::atomic::Ordering::Relaxed),
        1,
        "an ordinary Deliver that was not fenced incremented the refusal counter anyway"
    );
}

/// Property: a `Deliver` naming the `update` channel is never stored, so
/// it can never be replayed or broadcast to a phone; the identical shape
/// on an ordinary channel is stored as usual. Both fields are set to the
/// same value in each half here on purpose, so this test isolates the
/// value check from the equality check the next test covers — see that
/// test's own doc comment for why the two must be separate.
///
/// Mutation: delete the `is_update_channel` checks from the `Deliver` arm
/// of `handle_cp` (leaving the equality check in place) — the first half
/// of this test then fails, because the deploy-shaped frame lands in the
/// hub.
#[tokio::test]
async fn a_deliver_naming_update_is_never_stored() {
    let app = app_for_test();

    handle_cp(
        &app,
        CpToTun::Deliver {
            channel: UPDATE.to_string(),
            frame: frame_on(UPDATE, "a deploy card"),
        },
    )
    .await;
    assert!(
        matches!(
            app.hub.lock().await.replay(UPDATE, 0, 0),
            proto::replay::Replay::Complete(f) if f.is_empty()
        ),
        "a Deliver naming the update channel was stored anyway"
    );

    handle_cp(
        &app,
        CpToTun::Deliver {
            channel: "control".to_string(),
            frame: frame("ordinary deliver"),
        },
    )
    .await;
    assert!(
        matches!(
            app.hub.lock().await.replay("control", 0, 0),
            proto::replay::Replay::Complete(f) if !f.is_empty()
        ),
        "an ordinary-channel Deliver was fenced too"
    );
}

/// Property: a `Deliver` whose outer `channel` names an ordinary channel
/// but whose *frame* carries `channel: "update"` is refused just the
/// same — the exact shape a forger on the cp link can send, since
/// `Hub::ingest` stores and the hub broadcasts by the frame's own
/// channel, never by this outer field. Checking only the outer field (an
/// earlier version of this fence did exactly that) would store this
/// frame on `update` and broadcast it to every device subscribed there.
///
/// Every other fence test in this file sets both channel fields to the
/// same value, which is exactly the blindness that let the mismatch bug
/// ship — a test that can't tell "checks the outer field" from "checks
/// the frame's field" can't catch a fence that checks the wrong one.
/// This test is the one that can.
///
/// Mutation: revert the whole arm to checking only
/// `is_update_channel(&channel)`, the exact shape of the original bug —
/// the frame is then stored under `update`, because `channel` alone
/// reads `"trace/m1"`. (Deleting *only* the equality check here does not
/// fail this particular test, because `is_update_channel(&frame.channel)`
/// independently catches this exact shape once channel/frame values are
/// checked on both fields; the sibling test below isolates the equality
/// check specifically, for a mismatch where neither field is `update`.)
#[tokio::test]
async fn a_deliver_whose_frame_channel_disagrees_with_its_outer_channel_is_refused() {
    let app = app_for_test();

    handle_cp(
        &app,
        CpToTun::Deliver {
            channel: "trace/m1".to_string(),
            frame: frame_on(UPDATE, "forged deploy card"),
        },
    )
    .await;

    assert!(
        matches!(
            app.hub.lock().await.replay(UPDATE, 0, 0),
            proto::replay::Replay::Complete(f) if f.is_empty()
        ),
        "a Deliver with a forged frame.channel of `update` was stored under `update` anyway"
    );
    assert!(
        matches!(
            app.hub.lock().await.replay("trace/m1", 0, 0),
            proto::replay::Replay::Complete(f) if f.is_empty()
        ),
        "a Deliver with mismatched channel fields was stored under the outer channel \
         instead of being refused outright"
    );
}

/// Property, isolated from the value check above: a `Deliver` whose two
/// channel fields disagree is refused **even when neither one is
/// `update`**. Refusing any disagreement outright, rather than checking
/// only whether either field happens to say `update`, closes the whole
/// class of mismatch rather than only the one channel a value check can
/// name. This is the one test in the file where deleting only the
/// equality check (and nothing else) changes the outcome, because with
/// both fields naming ordinary channels, `is_update_channel` never fires
/// on either one.
///
/// Mutation: delete the `channel != frame.channel` check from the
/// `Deliver` arm, leaving the `is_update_channel` value checks in place
/// — this frame is then stored under `trace/m2` (the frame's own
/// channel; `Hub::ingest` keys off it), and the assertion below fails.
#[tokio::test]
async fn a_deliver_with_mismatched_channel_fields_is_refused_even_when_neither_is_update() {
    let app = app_for_test();

    handle_cp(
        &app,
        CpToTun::Deliver {
            channel: "trace/m1".to_string(),
            frame: frame_on("trace/m2", "mismatched but not update"),
        },
    )
    .await;

    assert!(
        matches!(
            app.hub.lock().await.replay("trace/m2", 0, 0),
            proto::replay::Replay::Complete(f) if f.is_empty()
        ),
        "a Deliver with mismatched, non-update channel fields was stored under the frame's \
         own channel anyway"
    );
    assert!(
        matches!(
            app.hub.lock().await.replay("trace/m1", 0, 0),
            proto::replay::Replay::Complete(f) if f.is_empty()
        ),
        "a Deliver with mismatched, non-update channel fields was stored under the outer \
         channel anyway"
    );
}

/// Property: a `History` reply naming `update` never reaches the device
/// it was addressed to; the identical reply on an ordinary channel does.
/// Every frame carries the same channel as the outer field on purpose —
/// see the mismatch test below for the case where they disagree.
///
/// Mutation: delete the `is_update_channel` checks from the `History` arm
/// (leaving the equality check in place) — the first half fails, because
/// the deploy-shaped reply reaches the device's direct channel.
#[tokio::test]
async fn a_history_reply_naming_update_never_reaches_a_device() {
    let app = app_for_test();
    let (tx, mut rx) = mpsc::channel(4);
    app.direct.lock().await.insert("dev".to_string(), tx);

    handle_cp(
        &app,
        CpToTun::History {
            device_id: "dev".to_string(),
            channel: UPDATE.to_string(),
            frames: vec![frame_on(UPDATE, "a deploy card")],
            ask: 0,
        },
    )
    .await;
    assert!(
        rx.try_recv().is_err(),
        "a History reply naming the update channel reached the device"
    );

    handle_cp(
        &app,
        CpToTun::History {
            device_id: "dev".to_string(),
            channel: "trace/m1".to_string(),
            frames: vec![frame_on("trace/m1", "ordinary history")],
            ask: 0,
        },
    )
    .await;
    assert!(
        rx.try_recv().is_ok(),
        "an ordinary-channel History reply was fenced too"
    );
}

/// Property: a `History` reply whose outer `channel` claims an ordinary
/// channel but whose frames carry `channel: "update"` is refused just
/// the same — the exact shape a forger can send, reproducing the same
/// class of bug the `Deliver` mismatch test names, on the arm that also
/// answers a device directly (`app.direct`) rather than through the hub.
///
/// Mutation: revert the whole arm to checking only
/// `is_update_channel(&channel)`, the original bug's shape — the forged
/// frame then reaches the device, because `channel` alone reads
/// `"trace/m1"`. (As with the `Deliver` mismatch test, deleting only the
/// equality check does not fail this particular test on its own, since
/// `frames.iter().any(is_update_channel)` independently catches this
/// exact shape; the sibling test below isolates the equality check.)
#[tokio::test]
async fn a_history_reply_whose_frame_channel_disagrees_with_its_outer_channel_is_refused() {
    let app = app_for_test();
    let (tx, mut rx) = mpsc::channel(4);
    app.direct.lock().await.insert("dev".to_string(), tx);

    handle_cp(
        &app,
        CpToTun::History {
            device_id: "dev".to_string(),
            channel: "trace/m1".to_string(),
            frames: vec![frame_on(UPDATE, "forged deploy card")],
            ask: 0,
        },
    )
    .await;

    assert!(
        rx.try_recv().is_err(),
        "a History reply with mismatched channel fields reached the device"
    );
}

/// Property, isolated from the value check above: a `History` reply
/// whose frames disagree with its outer channel is refused **even when
/// neither one is `update`**. Deleting only the equality check does not
/// change the outcome of the sibling test above (the value check on
/// `frames` still catches an `update`-shaped forgery independently); this
/// is the test where it does.
///
/// Mutation: delete the `frames.iter().any(|f| f.channel != channel)`
/// check from the `History` arm, leaving the `is_update_channel` value
/// checks in place — this reply then reaches the device (neither
/// `"trace/m1"` nor `"trace/m2"` is `update`), and the assertion below
/// fails.
#[tokio::test]
async fn a_history_reply_with_mismatched_channel_fields_is_refused_even_when_neither_is_update() {
    let app = app_for_test();
    let (tx, mut rx) = mpsc::channel(4);
    app.direct.lock().await.insert("dev".to_string(), tx);

    handle_cp(
        &app,
        CpToTun::History {
            device_id: "dev".to_string(),
            channel: "trace/m1".to_string(),
            frames: vec![frame_on("trace/m2", "mismatched but not update")],
            ask: 0,
        },
    )
    .await;

    assert!(
        rx.try_recv().is_err(),
        "a History reply with mismatched, non-update channel fields reached the device"
    );
}

/// Property: a `Tail` reply naming `update` never reaches the device it
/// was addressed to; the identical reply on an ordinary channel does.
/// `Tail`'s relay runs on its own spawned task, so this sleeps briefly
/// to give it a chance to run before either assertion. Every frame
/// carries the same channel as the outer field on purpose — see the
/// mismatch test below for the case where they disagree.
///
/// Mutation: delete the `is_update_channel` checks from the `Tail` arm
/// (leaving the equality check in place) — the first half fails, because
/// the deploy-shaped reply reaches the device's direct channel.
#[tokio::test]
async fn a_tail_reply_naming_update_never_reaches_a_device() {
    let app = app_for_test();
    let (tx, mut rx) = mpsc::channel(4);
    app.direct.lock().await.insert("dev".to_string(), tx);

    handle_cp(
        &app,
        CpToTun::Tail {
            device_id: "dev".to_string(),
            channel: UPDATE.to_string(),
            frames: vec![frame_on(UPDATE, "a deploy card")],
            missing_from: 0,
            missing_to: 0,
            ask: 0,
        },
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        rx.try_recv().is_err(),
        "a Tail reply naming the update channel reached the device"
    );

    handle_cp(
        &app,
        CpToTun::Tail {
            device_id: "dev".to_string(),
            channel: "trace/m1".to_string(),
            frames: vec![frame_on("trace/m1", "ordinary tail")],
            missing_from: 0,
            missing_to: 0,
            ask: 0,
        },
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        rx.try_recv().is_ok(),
        "an ordinary-channel Tail reply was fenced too"
    );
}

/// Property: a `Tail` reply whose outer `channel` claims an ordinary
/// channel but whose frames carry `channel: "update"` is refused just the
/// same — the third arm of the same reproduction, and the one whose
/// relay runs on a spawned task, so this also proves the mismatch check
/// runs *before* that task is ever spawned rather than being raced by it.
///
/// Mutation: revert the whole arm to checking only
/// `is_update_channel(&channel)`, the original bug's shape — the forged
/// frame then reaches the device, because `channel` alone reads
/// `"trace/m1"`. (As with the other two arms, deleting only the equality
/// check does not fail this particular test on its own; the sibling test
/// below isolates it.)
#[tokio::test]
async fn a_tail_reply_whose_frame_channel_disagrees_with_its_outer_channel_is_refused() {
    let app = app_for_test();
    let (tx, mut rx) = mpsc::channel(4);
    app.direct.lock().await.insert("dev".to_string(), tx);

    handle_cp(
        &app,
        CpToTun::Tail {
            device_id: "dev".to_string(),
            channel: "trace/m1".to_string(),
            frames: vec![frame_on(UPDATE, "forged deploy card")],
            missing_from: 0,
            missing_to: 0,
            ask: 0,
        },
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    assert!(
        rx.try_recv().is_err(),
        "a Tail reply with mismatched channel fields reached the device"
    );
}

/// Property, isolated from the value check above: a `Tail` reply whose
/// frames disagree with its outer channel is refused **even when neither
/// one is `update`**.
///
/// Mutation: delete the `frames.iter().any(|f| f.channel != channel)`
/// check from the `Tail` arm, leaving the `is_update_channel` value
/// checks in place — this reply then reaches the device, and the
/// assertion below fails.
#[tokio::test]
async fn a_tail_reply_with_mismatched_channel_fields_is_refused_even_when_neither_is_update() {
    let app = app_for_test();
    let (tx, mut rx) = mpsc::channel(4);
    app.direct.lock().await.insert("dev".to_string(), tx);

    handle_cp(
        &app,
        CpToTun::Tail {
            device_id: "dev".to_string(),
            channel: "trace/m1".to_string(),
            frames: vec![frame_on("trace/m2", "mismatched but not update")],
            missing_from: 0,
            missing_to: 0,
            ask: 0,
        },
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    assert!(
        rx.try_recv().is_err(),
        "a Tail reply with mismatched, non-update channel fields reached the device"
    );
}

/// Property: a `Direct` frame whose own `frame.channel` is `update` never
/// reaches the device it was addressed to — `Direct` carries no separate
/// channel field, so the fence must read `frame.channel` rather than a
/// sibling like the other three arms have. The identical frame on an
/// ordinary channel is delivered.
///
/// Mutation: delete the `is_update_channel` check from the `Direct` arm
/// — the first half fails, because the deploy-shaped frame reaches the
/// device's direct channel.
#[tokio::test]
async fn a_direct_frame_on_update_never_reaches_a_device() {
    let app = app_for_test();
    let (tx, mut rx) = mpsc::channel(4);
    app.direct.lock().await.insert("dev".to_string(), tx);

    let mut deploy_frame = frame("a deploy card");
    deploy_frame.channel = UPDATE.to_string();
    handle_cp(
        &app,
        CpToTun::Direct {
            device_id: "dev".to_string(),
            frame: deploy_frame,
        },
    )
    .await;
    assert!(
        rx.try_recv().is_err(),
        "a Direct frame on the update channel reached the device"
    );

    handle_cp(
        &app,
        CpToTun::Direct {
            device_id: "dev".to_string(),
            frame: frame("ordinary direct answer"),
        },
    )
    .await;
    assert!(
        rx.try_recv().is_ok(),
        "an ordinary-channel Direct frame was fenced too"
    );
}

/// Property: `check_cp_peer` refuses a peer whose (injected) cgroup names
/// a completely different unit, and accepts one whose cgroup names
/// exactly the configured one.
///
/// Mutation: change `check_cp_peer`'s `cgroup_names_unit(&cgroup, unit)`
/// to always return `true` — the resident-shaped cgroup is then accepted
/// and the first assertion fails.
#[test]
fn check_cp_peer_matches_only_the_configured_unit() {
    assert!(
        check_cp_peer(1234, "tunel-cp.service", &|_| Ok(
            "0::/resident-x.service\n".to_string()
        ))
        .is_err(),
        "a resident's cgroup was accepted as the control plane's"
    );
    assert!(
        check_cp_peer(1234, "tunel-cp.service", &|_| Ok(
            "0::/tunel-cp.service\n".to_string()
        ))
        .is_ok(),
        "the control plane's own cgroup was refused"
    );
}

/// Property: a unit whose name merely *contains* the configured unit as
/// a substring — e.g. a resident's own transient unit
/// `resident-tunel-cp.service-x.service`, which a crafted `model_id` of
/// `"tunel-cp.service-x"` produces — is refused. This is exactly the case
/// a naive `cgroup.contains(unit)` comparison accepts and the whole-
/// segment comparison `cgroup_names_unit` performs does not; the previous
/// test's two cases (a completely unrelated unit, and an exact match)
/// cannot distinguish "checks the whole segment" from "checks a
/// substring," because neither of its cgroups contains the configured
/// unit as a substring without also being an exact segment match (or a
/// non-match at all) — this test is the one that can.
///
/// Mutation: change `check_cp_peer` back to `cgroup.contains(unit)` —
/// this test fails, because the substring is present even though no path
/// segment equals `tunel-cp.service`.
#[test]
fn check_cp_peer_refuses_a_unit_that_merely_contains_the_name_as_a_substring() {
    assert!(
        check_cp_peer(1234, "tunel-cp.service", &|_| Ok(
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/\
             resident-tunel-cp.service-x.service\n"
                .to_string()
        ))
        .is_err(),
        "a unit whose name merely contains the configured unit as a substring was accepted"
    );
}

/// Property: an empty configured unit refuses every peer rather than
/// matching every cgroup line's leading empty path segment (every
/// absolute cgroup path has one: `"/foo/bar".split('/')` yields
/// `["", "foo", "bar"]`).
///
/// Mutation: delete the `unit.is_empty()` guard from `check_cp_peer` —
/// this test fails because the empty unit matches the leading empty
/// segment of any real cgroup line.
#[test]
fn check_cp_peer_refuses_an_empty_configured_unit() {
    assert!(
        check_cp_peer(1234, "", &|_| Ok("0::/tunel-cp.service\n".to_string())).is_err(),
        "an empty configured unit matched a real peer's cgroup"
    );
}

/// Property: `run_unix` refuses a connection at accept, before reading
/// anything it sends, when the configured peer check's cgroup reader
/// names something other than the control plane — and it does so by
/// actually closing the socket, not by silently ignoring what arrives.
/// Drives the real accept path against a real `UnixListener`, so the
/// `SO_PEERCRED` sample is a real one (this test process's own pid); the
/// injected reader stands in for what `/proc/<pid>/cgroup` would say.
/// Also asserts the refusal is counted: a refused connection is the
/// louder security signal of the two `cp_link_refusals` covers (an
/// active probe of the socket, not just one malformed message on a
/// connection that was already let in), so it must not be the quieter
/// one in the code.
///
/// Mutation: change `check_cp_peer`'s `cgroup_names_unit(&cgroup, unit)`
/// to always return `true` — the connection is then served, the
/// `Deliver` this test sends is stored, and all three assertions fail.
#[tokio::test]
async fn a_peer_whose_injected_cgroup_names_a_resident_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let sock_path = dir.path().join("cp.sock");
    let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
    let app = app_for_test();
    let (_cp_tx, cp_rx) = mpsc::channel(8);

    let handle = tokio::spawn(run_unix(
        app.clone(),
        listener,
        cp_rx,
        Some("tunel-cp.service".to_string()),
        |_pid| Ok("0::/resident-x.service\n".to_string()),
    ));

    let mut client = tokio::net::UnixStream::connect(&sock_path).await.unwrap();
    let line = serde_json::to_string(&CpToTun::Deliver {
        channel: "control".into(),
        frame: frame("should never be stored"),
    })
    .unwrap();
    // Best-effort: the server may already have closed its end by the
    // time this write happens, and that is exactly the property under
    // test, not a reason to fail the write.
    let _ = client.write_all(format!("{line}\n").as_bytes()).await;

    let mut buf = [0u8; 8];
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), client.read(&mut buf))
        .await
        .expect("timed out waiting for the refused connection to close");
    // The server drops the accepted stream without reading the line this
    // test just wrote, which the kernel is free to surface as either a
    // clean EOF or a reset — both mean the same thing here: the
    // connection was not served.
    match result {
        Ok(0) => {}
        Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => {}
        other => panic!("a refused peer's connection was not closed: {other:?}"),
    }

    assert!(
        matches!(
            app.hub.lock().await.replay("control", 0, 0),
            proto::replay::Replay::Complete(f) if f.is_empty()
        ),
        "a refused peer's frame was stored anyway"
    );
    assert_eq!(
        app.cp_link_refusals
            .load(std::sync::atomic::Ordering::Relaxed),
        1,
        "a peer-check refusal at accept did not increment the shared refusal counter"
    );

    handle.abort();
}

/// An activity map arriving here is this daemon's only news that a
/// resident has gone. Property: ingesting one drops every device's opt-ins
/// for residents it does not name, and leaves the ones it does alone.
///
/// The surviving id is the half that matters. A prune that simply cleared
/// every set would pass an assertion about the removed one, and would
/// silence every alert the operator asked for on every state change.
///
/// Mutation: make the ingest arm collect the ids from an empty vector
/// rather than from the frame — `live` survives, and this fails.
#[tokio::test]
async fn an_activity_map_prunes_opt_ins_for_residents_it_does_not_name() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_rooted_at(dir.path());
    let device = {
        let mut reg = crate::registry::Registry::load_or_create(&app.registry_path).unwrap();
        let id = reg
            .enroll("phone", &[3u8; 32], &hex::encode([4u8; 32]))
            .unwrap()
            .device_id;
        reg.set_notify(&id, "live", true).unwrap();
        reg.set_notify(&id, "gone", true).unwrap();
        id
    };

    let map = proto::frame::Frame {
        kind: proto::payload::MODELS.to_string(),
        model_id: None,
        body: Some(serde_json::json!({
            "models": [{ "id": "live", "state": "running", "last_activity": 0 }]
        })),
        ..frame("ignored")
    };
    handle_cp(
        &app,
        CpToTun::Deliver {
            channel: "control".into(),
            frame: map,
        },
    )
    .await;

    let reg = crate::registry::Registry::load_or_create(&app.registry_path).unwrap();
    assert_eq!(
        reg.notify_models(&device),
        ["live".to_string()].into_iter().collect(),
        "the map's own ids are what the opt-ins were pruned to"
    );

    // And the map itself still reached the hub: pruning is something the
    // ingest does as well as its job, never instead of it.
    assert!(
        matches!(
            app.hub.lock().await.replay("control", 0, 0),
            proto::replay::Replay::Complete(f) if f.iter().any(|x| x.kind == proto::payload::MODELS)
        ),
        "the activity map was pruned against but never stored"
    );
}

/// Property: `run_unix` serves a connection normally when the configured
/// peer check's cgroup reader names the control plane — the complement
/// of the refusal test above, so that test alone can't pass an
/// implementation that refuses every connection regardless of what the
/// reader says.
///
/// Mutation: make `check_cp_peer` always return `Err(..)` regardless of
/// `cgroup_reader`'s answer — this test's `Deliver` never reaches the
/// hub and the assertion below fails.
#[tokio::test]
async fn a_peer_whose_injected_cgroup_names_the_control_plane_is_served() {
    let dir = tempfile::tempdir().unwrap();
    let sock_path = dir.path().join("cp.sock");
    let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
    let app = app_for_test();
    let (_cp_tx, cp_rx) = mpsc::channel(8);

    let handle = tokio::spawn(run_unix(
        app.clone(),
        listener,
        cp_rx,
        Some("tunel-cp.service".to_string()),
        |_pid| Ok("0::/tunel-cp.service\n".to_string()),
    ));

    let mut client = tokio::net::UnixStream::connect(&sock_path).await.unwrap();
    let line = serde_json::to_string(&CpToTun::Deliver {
        channel: "control".into(),
        frame: frame("stored"),
    })
    .unwrap();
    client
        .write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();

    let mut stored = false;
    for _ in 0..50 {
        if let proto::replay::Replay::Complete(frames) =
            app.hub.lock().await.replay("control", 0, 0)
        {
            if !frames.is_empty() {
                stored = true;
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(stored, "an accepted peer's frame was never stored");

    handle.abort();
}

// ------------------------------------------------- refusals find their asker

/// A device-sent command on `control`, signed: the nonce is inside
/// `body.payload`, the only place a signed command carries one.
fn signed_command(kind: &str, nonce: &str) -> proto::frame::Frame {
    let mut f = frame("command");
    f.kind = kind.to_string();
    f.body = Some(serde_json::json!({
        "payload": serde_json::json!({ "action": kind, "nonce": nonce }).to_string(),
        "sig": "x",
    }));
    f
}

/// The control plane's `request_refused` for `nonce`.
fn refusal_of(command: &str, nonce: &str) -> proto::frame::Frame {
    let mut f = frame("refused");
    f.kind = proto::payload::REQUEST_REFUSED.to_string();
    f.model_id = None;
    f.body = Some(serde_json::json!({ "command": command, "nonce": nonce }));
    f
}

/// What one connection received: the frame's kind and nonce.
type Received = Option<(String, String)>;

/// One device holding two connections: A, the older, which sent the command,
/// and B, the newer, which the device route names.
struct TwoConnections {
    answers: crate::answers::AnswerRoutes,
    direct: Mutex<HashMap<String, mpsc::Sender<ServerMsg>>>,
    a_tx: mpsc::Sender<ServerMsg>,
    a_rx: mpsc::Receiver<ServerMsg>,
    b_rx: mpsc::Receiver<ServerMsg>,
}

const CONN_A: u64 = 1;

impl TwoConnections {
    fn new() -> Self {
        let (a_tx, a_rx) = mpsc::channel(128);
        let (b_tx, b_rx) = mpsc::channel(128);
        Self {
            answers: crate::answers::AnswerRoutes::default(),
            direct: Mutex::new(HashMap::from([("phone".to_string(), b_tx)])),
            a_tx,
            a_rx,
            b_rx,
        }
    }

    async fn a_sends(&self, frame: proto::frame::Frame) {
        let mut msg = proto::link::TunToCp::Inbound {
            device_id: "phone".into(),
            frame,
        };
        self.answers.stamp(&mut msg, CONN_A, &self.a_tx).await;
    }

    async fn answer(&self, frame: proto::frame::Frame) {
        deliver_direct(
            &self.direct,
            &Mutex::new(HashMap::new()),
            &self.answers,
            "phone",
            frame,
        )
        .await;
    }

    /// The kind and nonce of what A, then B, received; `None` for nothing.
    fn received(&mut self) -> (Received, Received) {
        fn read(rx: &mut mpsc::Receiver<ServerMsg>) -> Received {
            match rx.try_recv() {
                Ok(ServerMsg::Frame { frame }) => Some((
                    frame.kind.clone(),
                    frame.body.as_ref().unwrap()["nonce"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                )),
                Ok(other) => panic!("a connection was sent {other:?}"),
                Err(_) => None,
            }
        }
        (read(&mut self.a_rx), read(&mut self.b_rx))
    }
}

async fn a_refusal_of_a_published_command_returns_to_its_sender(kind: &str) {
    let mut two = TwoConnections::new();
    two.a_sends(signed_command(kind, "n-1")).await;
    two.answer(refusal_of(kind, "n-1")).await;
    assert_eq!(
        two.received(),
        (
            Some((
                proto::payload::REQUEST_REFUSED.to_string(),
                "n-1".to_string()
            )),
            None
        ),
        "a refusal of a {kind} went to the device's newest connection, which never sent it"
    );
}

/// A `stop`'s acknowledgement is published, so no answer route was ever
/// recorded for it; its refusal has a route of its own, to the connection
/// that sent it.
#[tokio::test]
async fn a_refusal_returns_to_the_connection_that_sent_a_published_command() {
    a_refusal_of_a_published_command_returns_to_its_sender("stop").await;
}

#[tokio::test]
async fn a_refusal_returns_to_the_connection_that_sent_a_published_compact() {
    a_refusal_of_a_published_command_returns_to_its_sender("compact").await;
}

/// A direct answer keeps the route it always had, and a refusal naming the
/// same nonce does not use that route up.
#[tokio::test]
async fn an_ordinary_direct_answer_keeps_its_route() {
    let mut two = TwoConnections::new();
    let mut read = frame("read");
    read.kind = "read".into();
    read.body = Some(serde_json::json!({ "model_id": "m1", "path": "a", "nonce": "n-read" }));
    two.a_sends(read).await;

    two.answer(refusal_of("read", "n-read")).await;
    assert_eq!(
        two.received(),
        (
            Some((
                proto::payload::REQUEST_REFUSED.to_string(),
                "n-read".to_string()
            )),
            None
        )
    );
    assert_eq!(two.answers.pending_for_conn(CONN_A).await, 1);

    let mut window = frame("the window");
    window.body = Some(serde_json::json!({ "text": "the window", "nonce": "n-read" }));
    two.answer(window).await;
    assert_eq!(
        two.received(),
        (
            Some(("file_window".to_string(), "n-read".to_string())),
            None
        ),
        "a read's own answer lost its route"
    );
}

/// Only a `request_refused` reads the refusal routes. Any other direct frame
/// naming a refusal route's nonce takes the device route, as it did before
/// refusal routes existed, and leaves the route where it is.
#[tokio::test]
async fn a_frame_that_is_not_a_refusal_never_reads_the_refusal_routes() {
    let mut two = TwoConnections::new();
    two.a_sends(signed_command("stop", "n-stop")).await;
    let mut other = frame("other");
    other.body = Some(serde_json::json!({ "nonce": "n-stop" }));
    two.answer(other).await;
    assert_eq!(
        two.received(),
        (
            None,
            Some(("file_window".to_string(), "n-stop".to_string()))
        )
    );
    assert_eq!(two.answers.refusal_routes_for_conn(CONN_A).await, 1);
}

/// A closed connection takes its refusal routes with it, and those routes are
/// counted apart from the answer routes.
#[tokio::test]
async fn refusal_routes_go_with_their_connection() {
    let two = TwoConnections::new();
    two.a_sends(signed_command("stop", "n-stop")).await;
    assert_eq!(two.answers.refusal_routes_for_conn(CONN_A).await, 1);
    assert_eq!(
        two.answers.pending_for_conn(CONN_A).await,
        0,
        "a refusal route was counted as an answer route"
    );
    two.answers.forget_conn(CONN_A).await;
    assert_eq!(two.answers.refusal_routes_for_conn(CONN_A).await, 0);
    assert!(two.answers.take_refusal("phone", "n-stop").await.is_none());
}

/// A command that succeeds never has its refusal route taken, so each
/// connection keeps at most `MAX_REFUSAL_ROUTES_PER_CONN`, dropping its
/// oldest. Another connection's routes are not touched.
#[tokio::test]
async fn refusal_routes_are_bounded_per_connection() {
    let two = TwoConnections::new();
    let (other_tx, _other_rx) = mpsc::channel(1);
    let mut elsewhere = proto::link::TunToCp::Inbound {
        device_id: "phone".into(),
        frame: signed_command("stop", "n-other"),
    };
    two.answers.stamp(&mut elsewhere, 2, &other_tx).await;
    let max = crate::answers::MAX_REFUSAL_ROUTES_PER_CONN;
    for at in 0..=max {
        two.a_sends(signed_command("stop", &format!("n-{at}")))
            .await;
    }
    assert_eq!(two.answers.refusal_routes_for_conn(CONN_A).await, max);
    assert_eq!(two.answers.refusal_routes_for_conn(2).await, 1);
    assert!(
        two.answers.take_refusal("phone", "n-0").await.is_none(),
        "the oldest route was kept past the bound"
    );
    assert!(two.answers.take_refusal("phone", "n-1").await.is_some());
    assert!(two
        .answers
        .take_refusal("phone", &format!("n-{max}"))
        .await
        .is_some());
}
