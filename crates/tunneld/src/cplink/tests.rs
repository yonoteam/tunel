use super::*;
use std::collections::HashMap;
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex;

/// Construct handler state without starting a daemon.
fn app_for_test() -> Arc<App> {
    let dir = tempfile::tempdir().unwrap();
    app_rooted_at(dir.path())
}

/// The helper uses a per-app nonce log so tests cannot spend each other's
/// nonces.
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
    Arc::new(app_value(dir))
}

pub(crate) fn app_value(dir: &std::path::Path) -> App {
    let (cp_tx, _cp_rx) = mpsc::channel(1024);
    let (updater_tx, _updater_rx) = mpsc::channel(1024);
    App {
        hub: Mutex::new(crate::hub::Hub::new(64)),
        keys: proto::identity::Keys::generate(),
        registry_path: dir.join("registry.json"),
        cp_tx,
        updater_tx,
        deploy_decisions: Default::default(),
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
    }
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

/// Vary the frame channel independently of the outer channel to
/// distinguish value checks from equality checks.
fn frame_on(channel: &str, text: &str) -> proto::frame::Frame {
    let mut f = frame(text);
    f.channel = channel.to_string();
    f
}

/// Check both delivery to the requester and absence on the other route.
/// Either alone permits an implementation that drops or broadcasts
/// every reply. App answers must reach the opening connection, even
/// when the same device has a newer connection.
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
    app.answers.stamp(&mut open, 4, &opener_tx, None).await;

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
            manifest: Some(false),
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
    assert_eq!(body["manifest"], false);
    assert_eq!(body["nonce"], "n1");
    assert!(
        newest_rx.try_recv().is_err(),
        "the answer was also handed to the device's newest connection"
    );
}

#[tokio::test]
async fn an_app_answer_without_manifest_sends_none() {
    let app = app_for_test();
    let (tx, mut rx) = mpsc::channel(4);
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
    app.answers.stamp(&mut open, 4, &tx, None).await;
    handle_cp(
        &app,
        CpToTun::AppReady {
            device_id: "phone".into(),
            conn: 4,
            nonce: Some("n1".into()),
            model_id: "m1".into(),
            path: "site".into(),
            name: "Notes".into(),
            port: 21641,
            started: true,
            manifest: None,
        },
    )
    .await;
    let Ok(ServerMsg::Frame { frame }) = rx.try_recv() else {
        panic!("no app_ready");
    };
    assert!(frame.body.unwrap().get("manifest").is_none());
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
    app.answers.stamp(&mut open, 4, &opener_tx, None).await;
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

/// A phone may disconnect before its answer arrives. Drop that reply
/// rather than send it to whichever device remains connected.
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

/// Installed apps and Safari tabs can share a device id. Route dictation
/// results to the requesting connection, or another tab discards them
/// while the requesting page waits until its deadline.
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

/// Check intended delivery and isolation together for capabilities.
/// A preview URL sent to another phone authorizes a plain GET of the
/// resident's file without a Noise session.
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

/// The daemon accepts the legacy `scripts` field during mixed-version restarts.
/// Dropping an otherwise valid mint leaves the phone waiting for its
/// preview-answer deadline without a specific refusal.
#[tokio::test]
async fn a_mint_from_a_control_plane_that_still_writes_scripts_still_sends() {
    let app = app_for_test();
    let (asked_tx, mut asked_rx) = mpsc::channel(4);
    app.direct
        .lock()
        .await
        .insert("asked".to_string(), asked_tx);

    // Derive the legacy example from current serialization so all fields
    // except the deliberately added legacy field stay current.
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

/// A legacy HTML mint is unservable and rejected by the phone. Count
/// the refusal and send no unusable frame.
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

/// An empty token would produce `preview/`, not a usable capability URL.
/// Count the refusal without building a frame.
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

/// The test checks control-link refusal counts independently of logs, with no
/// increment for admitted messages. These refusals have no phone-readable trace
/// record.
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

/// The test keeps both channel fields equal to isolate the `update` value
/// check. It also verifies an ordinary channel still publishes.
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

/// A forged outer ordinary channel must not hide an `update` frame:
/// the hub stores and broadcasts by the frame's own channel. Checking
/// only the outer value admits this forgery.
///
/// Removing equality alone does not fail this case because the inner
/// `update` value check still rejects it. The non-update mismatch test
/// separately proves equality is enforced.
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

/// The test uses two non-update channels to isolate equality enforcement.
/// Removing only `channel != frame.channel` stores the frame on `trace/m2` and
/// fails this test, while either `update` value check remains inactive.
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

/// Equal inner and outer `update` channels isolate the value check.
/// Retain the ordinary-channel
/// case to reject an implementation that drops every history answer.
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

/// The test exercises the channel-forgery case on direct history routing.
/// Checking only the ordinary outer channel would deliver an `update` frame to
/// the device. Removing equality alone is insufficient to fail this case
/// because the frame-channel value check also rejects it.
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

/// The test uses mismatched ordinary channels so only the equality check can
/// refuse the reply.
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

/// The test keeps channel fields equal to isolate the `update` value check.
/// Allow the spawned tail relay to run before assertions. The ordinary-channel
/// case rejects implementations that drop every reply.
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

/// The handler rejects a forged inner `update` channel before spawning the
/// relay. Checking only the ordinary outer channel admits the forgery. Removing
/// equality alone still leaves the inner `update` check, so the separate
/// non-update mismatch case is required to prove equality enforcement.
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

/// The test uses two ordinary channels to isolate equality enforcement.
/// Removing the frame/outer mismatch check delivers this tail even while
/// `update` value checks remain.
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

/// The frame channel is `Direct`'s only channel field. Also verify an
/// ordinary frame still reaches the device.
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

/// The test retains the matching control-plane case to check valid admission
/// too.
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

/// A crafted `model_id` of `tunel-cp.service-x` produces a resident unit
/// whose name contains the configured unit without a whole-segment match.
/// Replacing `cgroup_names_unit` with `contains` fails this case, whereas
/// unrelated and exact-match cases would both still pass.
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

/// An empty unit matches an absolute path's leading empty segment.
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

/// The test exercises refusal before reading on a real Unix socket with real
/// `SO_PEERCRED`, injecting only the cgroup text. Check socket closure, absence
/// of publication and the shared refusal count. Count refused connections too:
/// opening the socket actively probes admission, unlike a refused message on an
/// admitted connection.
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
    // The server may close before this write. That is the expected refusal,
    // so a write failure is not a test failure.
    let _ = client.write_all(format!("{line}\n").as_bytes()).await;

    let mut buf = [0u8; 8];
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), client.read(&mut buf))
        .await
        .expect("timed out waiting for the refused connection to close");
    // Dropping a stream with unread bytes may report EOF or reset.
    // Both establish that the refused connection was closed.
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

/// Check retained as well as removed opt-ins. Clearing every set would
/// pass a deletion-only check while disabling alerts on live residents.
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

    // Pruning must not replace normal activity-map publication.
    assert!(
        matches!(
            app.hub.lock().await.replay("control", 0, 0),
            proto::replay::Replay::Complete(f) if f.iter().any(|x| x.kind == proto::payload::MODELS)
        ),
        "the activity map was pruned against but never stored"
    );
}

/// Pair the refusal test with real-socket admission so an always-refusing
/// implementation cannot pass.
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

/// Place the nonce inside the signed payload, as in real signed commands.
/// The placeholder signature is not verified by these routing tests.
fn signed_command(kind: &str, nonce: &str) -> proto::frame::Frame {
    let mut f = frame("command");
    f.kind = kind.to_string();
    f.body = Some(serde_json::json!({
        "payload": serde_json::json!({ "action": kind, "nonce": nonce }).to_string(),
        "sig": "x",
    }));
    f
}

fn refusal_of(command: &str, nonce: &str) -> proto::frame::Frame {
    let mut f = frame("refused");
    f.kind = proto::payload::REQUEST_REFUSED.to_string();
    f.model_id = None;
    f.body = Some(serde_json::json!({ "command": command, "nonce": nonce }));
    f
}

type Received = Option<(String, String)>;

/// Connection A sends the request. The newer B is the default device route.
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
        self.answers.stamp(&mut msg, CONN_A, &self.a_tx, None).await;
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

/// Published acknowledgements create no direct-answer route. Refusals
/// need their own route back to the command's sending connection.
#[tokio::test]
async fn a_refusal_returns_to_the_connection_that_sent_a_published_command() {
    a_refusal_of_a_published_command_returns_to_its_sender("stop").await;
}

#[tokio::test]
async fn a_refusal_returns_to_the_connection_that_sent_a_published_compact() {
    a_refusal_of_a_published_command_returns_to_its_sender("compact").await;
}

/// A refusal with the same nonce must not consume the ordinary answer
/// route needed for the subsequent file window.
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

/// Only `request_refused` may consume a refusal route. Other kinds
/// with that nonce retain normal device routing and leave it available.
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

/// Connection closure clears refusal routes separately from ordinary answer
/// routes.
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

/// Successful published commands leave unused refusal routes. Bound
/// them per connection, evicting oldest entries without changing
/// another connection's routes.
#[tokio::test]
async fn refusal_routes_are_bounded_per_connection() {
    let two = TwoConnections::new();
    let (other_tx, _other_rx) = mpsc::channel(1);
    let mut elsewhere = proto::link::TunToCp::Inbound {
        device_id: "phone".into(),
        frame: signed_command("stop", "n-other"),
    };
    two.answers.stamp(&mut elsewhere, 2, &other_tx, None).await;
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

fn read_from_a(nonce: &str) -> proto::frame::Frame {
    let mut read = frame("read");
    read.kind = "read".into();
    read.body = Some(serde_json::json!({ "model_id": "m1", "path": "a", "nonce": nonce }));
    read
}

/// A request the control plane never answers leaves its answer route behind
/// until the connection closes. Bound those routes per connection, evicting
/// the oldest first, without touching another connection's routes. An
/// answer whose route was evicted falls back to the device's route.
#[tokio::test]
async fn unanswered_answer_routes_are_bounded_per_connection() {
    let mut two = TwoConnections::new();
    let (other_tx, _other_rx) = mpsc::channel(1);
    let mut elsewhere = proto::link::TunToCp::Inbound {
        device_id: "phone".into(),
        frame: read_from_a("n-other"),
    };
    two.answers.stamp(&mut elsewhere, 2, &other_tx, None).await;
    let max = crate::answers::MAX_ANSWER_ROUTES_PER_CONN;
    for at in 0..=max {
        two.a_sends(read_from_a(&format!("n-{at}"))).await;
    }
    assert_eq!(two.answers.pending_for_conn(CONN_A).await, max);
    assert_eq!(two.answers.pending_for_conn(2).await, 1);

    let mut late = frame("late");
    late.body = Some(serde_json::json!({ "text": "late", "nonce": "n-0" }));
    two.answer(late).await;
    assert_eq!(
        two.received(),
        (None, Some(("file_window".to_string(), "n-0".to_string()))),
        "the oldest route was kept past the bound"
    );
    let mut kept = frame("kept");
    kept.body = Some(serde_json::json!({ "text": "kept", "nonce": "n-1" }));
    two.answer(kept).await;
    assert_eq!(
        two.received(),
        (Some(("file_window".to_string(), "n-1".to_string())), None),
        "a route inside the bound lost its connection"
    );
}

/// Tail and range asks count toward the same bound as nonce routes, so a
/// connection whose tails go unanswered cannot grow without limit either.
#[tokio::test]
async fn an_unanswered_tail_ask_counts_toward_the_answer_route_bound() {
    let two = TwoConnections::new();
    let mut tail = proto::link::TunToCp::TailRequest {
        device_id: "phone".into(),
        channel: "trace/m1".into(),
        after_seq: 0,
        tail: 3,
        ask: 0,
    };
    two.answers.stamp(&mut tail, CONN_A, &two.a_tx, None).await;
    let proto::link::TunToCp::TailRequest { ask, .. } = tail else {
        unreachable!()
    };
    let max = crate::answers::MAX_ANSWER_ROUTES_PER_CONN;
    for at in 0..max {
        two.a_sends(read_from_a(&format!("n-{at}"))).await;
    }
    assert_eq!(two.answers.pending_for_conn(CONN_A).await, max);
    assert!(
        two.answers.take_ask("phone", ask).await.is_none(),
        "the oldest route, a tail ask, was kept past the bound"
    );
    assert!(two.answers.take_nonce("phone", "n-0").await.is_some());
}

async fn ask_range(app: &App, conn: u64, tx: &mpsc::Sender<ServerMsg>, rid: Option<u64>) -> u64 {
    let mut range = proto::link::TunToCp::RangeRequest {
        device_id: "phone".into(),
        channel: "trace/m1".into(),
        from_seq: 1,
        to_seq: 4,
        from_part: 0,
        ask: 0,
    };
    app.answers.stamp(&mut range, conn, tx, rid).await;
    let proto::link::TunToCp::RangeRequest { ask, .. } = range else {
        unreachable!()
    };
    ask
}

fn history(device: &str, ask: u64, text: &str) -> CpToTun {
    CpToTun::History {
        device_id: device.into(),
        channel: "trace/m1".into(),
        frames: vec![frame_on("trace/m1", text)],
        ask,
    }
}

fn history_received(rx: &mut mpsc::Receiver<ServerMsg>) -> Option<(String, Option<u64>)> {
    match rx.try_recv() {
        Ok(ServerMsg::History { frames, rid, .. }) => Some((
            frames[0].body.as_ref().unwrap()["text"]
                .as_str()
                .unwrap()
                .to_string(),
            rid,
        )),
        Ok(other) => panic!("a connection was sent {other:?}"),
        Err(_) => None,
    }
}

/// Two connections of one device choose their request ids independently, so
/// the same `rid` on the same channel is not a shared request: each answer
/// returns by its server-minted ask, carrying the `rid` its asker sent.
#[tokio::test]
async fn two_connections_asking_with_the_same_rid_each_get_their_own_history() {
    let app = app_for_test();
    let (a_tx, mut a_rx) = mpsc::channel(4);
    let (b_tx, mut b_rx) = mpsc::channel(4);
    let a_ask = ask_range(&app, 1, &a_tx, Some(7)).await;
    let b_ask = ask_range(&app, 2, &b_tx, Some(7)).await;

    handle_cp(&app, history("tablet", a_ask, "for another device")).await;
    assert_eq!(
        (history_received(&mut a_rx), history_received(&mut b_rx)),
        (None, None),
        "an answer naming another device was delivered"
    );

    handle_cp(&app, history("phone", b_ask, "for b")).await;
    handle_cp(&app, history("phone", a_ask, "for a")).await;
    assert_eq!(
        history_received(&mut a_rx),
        Some(("for a".to_string(), Some(7)))
    );
    assert_eq!(
        history_received(&mut b_rx),
        Some(("for b".to_string(), Some(7)))
    );
}
