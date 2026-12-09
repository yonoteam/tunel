use proto::frame::{Frame, PROTO_V};
use proto::identity::{signed_body, Keys};
use proto::link::TunToCp;
use proto::payload::{NotifyState, ServerPayload as _, NOTIFY_STATE};
use proto::update::TunToUpdater;
use proto::wire::{ClientMsg, ServerMsg};
use std::collections::BTreeSet;
use tunneld::hub::Hub;
use tunneld::registry::Device;
use tunneld::session::{notify_state_frame, Effect, SessionState};

#[path = "../../proto/tests/common/signed_payloads.rs"]
mod signed_payloads;

fn dictation_payload(at: u64) -> serde_json::Value {
    serde_json::json!({
        "action":"dictate_begin", "model_id":"signed-target", "request_id":"phone-1",
        "left_context":"before ", "right_context":" after", "nonce":"d-1", "issued_at":at
    })
}

#[test]
fn dictation_begin_is_verified_fresh_single_use_and_kept_off_the_control_link() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut session = SessionState::new(device(&keys), nonces());
    let now = proto::frame::now_ms();
    for unsigned in [
        frame("dictate_begin", dictation_payload(now)),
        signed_frame(&Keys::generate(), "dictate_begin", dictation_payload(now)),
    ] {
        let effects = send(&mut session, &mut hub, unsigned);
        assert!(matches!(
            &effects[..],
            [Effect::ToClient(ServerMsg::Error { .. })]
        ));
    }
    for at in [0, now - proto::freshness::FRESHNESS_WINDOW_MS - 1] {
        let effects = send(
            &mut session,
            &mut hub,
            signed_frame(&keys, "dictate_begin", dictation_payload(at)),
        );
        let (_, command, reason, _) = only_refusal(&effects);
        assert_eq!(command, RefusedCommand::DictateBegin);
        assert_eq!(reason, RefusalReason::Stale);
    }
    let original = signed_frame(&keys, "dictate_begin", dictation_payload(now));
    let effects = send(&mut session, &mut hub, original.clone());
    let [Effect::DictateBegin {
        device_id,
        begin,
        frame,
    }] = &effects[..]
    else {
        panic!("a verified begin must use its dedicated effect: {effects:?}");
    };
    assert_eq!(device_id, &keys.device_id());
    assert_eq!(begin.model_id, "signed-target");
    assert_eq!(begin.request_id, "phone-1");
    assert_eq!(frame, &original, "CP needs the original signed bytes");
    let replay = send(&mut session, &mut hub, original);
    let (_, command, reason, _) = only_refusal(&replay);
    assert_eq!(command, RefusedCommand::DictateBegin);
    assert_eq!(reason, RefusalReason::Replayed);
}

#[test]
fn dictation_payloads_cannot_be_re_kinded_in_either_direction_or_spend_a_nonce_on_refusal() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut session = SessionState::new(device(&keys), nonces());
    let now = proto::frame::now_ms();
    for (kind, payload, command) in [
        ("stop", dictation_payload(now), RefusedCommand::Stop),
        (
            "dictate_begin",
            serde_json::json!({"action":"stop","model_id":"m1","nonce":"stop-1","issued_at":now}),
            RefusedCommand::DictateBegin,
        ),
    ] {
        let effects = send(&mut session, &mut hub, signed_frame(&keys, kind, payload));
        let (_, refused_command, reason, _) = only_refusal(&effects);
        assert_eq!(refused_command, command);
        assert_eq!(reason, RefusalReason::UnknownAction);
    }
    let effects = send(
        &mut session,
        &mut hub,
        signed_frame(&keys, "dictate_begin", dictation_payload(now)),
    );
    assert!(matches!(&effects[..], [Effect::DictateBegin { .. }]));
}

fn device(keys: &Keys) -> Device {
    Device {
        device_id: keys.device_id(),
        name: "phone".into(),
        noise_pub: hex::encode(&keys.noise_pub),
        sign_pub: keys.device_id(),
        enrolled_at: 0,
        push_subscription: None,
        push_failures: 0,
        notify_models: Default::default(),
        last_ip: None,
        last_seen_at: 0,
    }
}

/// Allocate a fresh nonce-log path per call in a process-lifetime directory. Sharing logs
/// would make unrelated tests trigger replay refusal. Replay tests explicitly reopen one
/// path.
fn nonces() -> std::sync::Arc<proto::freshness::NonceLog> {
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = DIR.get_or_init(|| tempfile::tempdir().expect("a temporary directory"));
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let path = dir.path().join(format!("nonces-{n}.log"));
    std::sync::Arc::new(
        proto::freshness::NonceLog::open(&path, proto::freshness::FRESHNESS_WINDOW_MS)
            .expect("a nonce log opens"),
    )
}

fn frame(kind: &str, body: serde_json::Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: Some("m1".into()),
        seq: 0,
        ts: 0,
        kind: kind.into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn trace(n: u64) -> Frame {
    Frame {
        channel: "trace/m1".into(),
        kind: "trace".into(),
        ..frame("trace", serde_json::json!({"n": n}))
    }
}

#[test]
fn subscribe_replays_gap_notice_then_available_frames() {
    let keys = Keys::generate();
    let mut hub = Hub::new(2);
    for n in 1..=5 {
        hub.ingest(trace(n));
    }
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: "trace/m1".into(),
            after_seq: 1,
            tail: 0,
        },
    );
    match &effects[0] {
        Effect::ToClient(ServerMsg::ReplayGap {
            missing_from: 2,
            missing_to: 3,
            ..
        }) => {}
        other => panic!("expected gap first, got {other:?}"),
    }
    let seqs: Vec<u64> = effects[1..]
        .iter()
        .map(|e| match e {
            Effect::ToClient(ServerMsg::Frame { frame }) => frame.seq,
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(seqs, vec![4, 5]);
    assert!(s.wants("trace/m1"));
    assert!(!s.wants("trace/other"));
}

/// This constant matches the app’s live-only control cursor, `Number.MAX_SAFE_INTEGER`,
/// independently of server constants.
const LIVE: u64 = 9_007_199_254_740_991;

/// Activity maps publish only when changed to avoid unnecessary redraws. A live-only
/// control subscription must also receive the latest map, or a quiet server would show an
/// empty resident list.
#[test]
fn subscribing_to_control_is_told_what_is_running_now() {
    let keys = Keys::generate();
    let mut hub = Hub::new(8);
    hub.ingest(frame(
        "models",
        serde_json::json!({"models": [{"id": "m1", "state": "running"}]}),
    ));
    // Heartbeats do not update the activity map. Subscribe while that state remains
    // unchanged.
    for _ in 0..3 {
        hub.ingest(frame("heartbeat", serde_json::json!({})));
    }

    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: "control".into(),
            after_seq: LIVE,
            tail: 0,
        },
    );

    let maps: Vec<&Frame> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::ToClient(ServerMsg::Frame { frame }) if frame.kind == "models" => Some(frame),
            _ => None,
        })
        .collect();
    assert_eq!(
        maps.len(),
        1,
        "a device subscribing to control was sent {} activity maps, so it has no idea what exists",
        maps.len()
    );
    assert_eq!(maps[0].body.as_ref().unwrap()["models"][0]["id"], "m1");
}

/// The session retains all same-sequence pieces of an oversized activity map for new
/// subscribers. Retaining only unsplit maps was observed to show `No sessions yet` with
/// six residents running after finished sub-agent rows enlarged the map.
#[test]
fn subscribing_to_control_is_sent_every_piece_of_a_split_map() {
    let keys = Keys::generate();
    let mut hub = Hub::new(4);
    for part in 0..3 {
        hub.ingest(Frame {
            model_id: None,
            seq: 9,
            part: Some(part),
            parts: Some(3),
            ..frame("models", serde_json::json!({ "chunk": part }))
        });
    }
    for _ in 0..10 {
        hub.ingest(frame("heartbeat", serde_json::json!({})));
    }

    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: "control".into(),
            after_seq: LIVE,
            tail: 0,
        },
    );

    let pieces: Vec<(u64, Option<u32>)> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::ToClient(ServerMsg::Frame { frame }) if frame.kind == "models" => {
                Some((frame.seq, frame.part))
            }
            _ => None,
        })
        .collect();
    assert_eq!(pieces, vec![(9, Some(0)), (9, Some(1)), (9, Some(2))]);
}

/// Reopening after heartbeats evict the map from the ring must still return current
/// activity. Keeping a map only while its frames remain in the ring left a live resident
/// absent from the session list until an unrelated launch republished activity.
/// With the deployed `replay_cap` and `heartbeat_ms`, eviction took hours of heartbeats.
/// The test `subscribing_to_control_is_told_what_is_running_now` covers only a few
/// heartbeats while the map remains in the ring.
#[test]
fn subscribing_to_control_after_the_ring_has_evicted_the_map_is_still_told_what_is_running() {
    let keys = Keys::generate();
    let mut hub = Hub::new(4);
    hub.ingest(frame(
        "models",
        serde_json::json!({"models": [{"id": "m1", "state": "running"}]}),
    ));
    // Evict the unchanged map using only heartbeats. Publishing another map would mask the
    // retention defect.
    for _ in 0..40 {
        hub.ingest(frame("heartbeat", serde_json::json!({})));
    }

    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: "control".into(),
            after_seq: LIVE,
            tail: 0,
        },
    );

    let maps: Vec<&Frame> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::ToClient(ServerMsg::Frame { frame }) if frame.kind == "models" => Some(frame),
            _ => None,
        })
        .collect();
    assert_eq!(
        maps.len(),
        1,
        "a device that reconnected after the ring evicted the map was sent {} of them",
        maps.len()
    );
    assert_eq!(maps[0].body.as_ref().unwrap()["models"][0]["id"], "m1");
}

/// The session does not add a second activity map when ordinary replay already includes
/// it, or the phone redraws the list twice.
#[test]
fn a_control_replay_that_already_carries_the_map_does_not_repeat_it() {
    let keys = Keys::generate();
    let mut hub = Hub::new(8);
    hub.ingest(frame(
        "models",
        serde_json::json!({"models": [{"id": "m1", "state": "running"}]}),
    ));
    hub.ingest(frame("heartbeat", serde_json::json!({})));

    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: "control".into(),
            after_seq: 0,
            tail: 0,
        },
    );

    let maps = effects
        .iter()
        .filter(
            |e| matches!(e, Effect::ToClient(ServerMsg::Frame { frame }) if frame.kind == "models"),
        )
        .count();
    assert_eq!(maps, 1, "the activity map was sent {maps} times");
}

/// Trace records are events, so live-only subscriptions must not receive a synthetic state
/// replay that duplicates transcript lines.
#[test]
fn subscribing_to_a_trace_replays_only_what_was_asked_for() {
    let keys = Keys::generate();
    let mut hub = Hub::new(8);
    for n in 1..=3 {
        hub.ingest(trace(n));
    }
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: "trace/m1".into(),
            after_seq: LIVE,
            tail: 0,
        },
    );
    assert!(
        effects.is_empty(),
        "a live trace subscription replayed {effects:?}"
    );
}

/// Serve conversation tails from the durable store. A newly restarted hub can return
/// `Replay::Complete` with no frames or gap despite a nonempty stored conversation, leaving
/// the phone blank.
#[test]
fn a_subscribe_with_a_tail_is_asked_of_the_store_not_the_ring() {
    let keys = Keys::generate();
    let mut hub = Hub::new(8);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: "trace/m1".into(),
            after_seq: 0,
            tail: 100,
        },
    );
    match &effects[..] {
        [Effect::ToCp(TunToCp::TailRequest {
            device_id,
            channel,
            after_seq,
            tail,
            ..
        })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(channel, "trace/m1");
            assert_eq!(*after_seq, 0);
            assert_eq!(*tail, 100);
        }
        other => panic!("a tail subscribe on an empty ring produced {other:?}"),
    }
    assert!(s.wants("trace/m1"));
}

/// The session uses the store even when the ring contains frames. The ring retains only
/// a suffix since daemon startup, so answering from both sources duplicates records and
/// makes results depend on restart timing.
#[test]
fn a_tail_subscribe_replays_nothing_from_the_ring_even_when_it_has_frames() {
    let keys = Keys::generate();
    let mut hub = Hub::new(8);
    for n in 1..=5 {
        hub.ingest(trace(n));
    }
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: "trace/m1".into(),
            after_seq: 0,
            tail: 3,
        },
    );
    let replayed = effects
        .iter()
        .filter(|e| matches!(e, Effect::ToClient(ServerMsg::Frame { .. })))
        .count();
    assert_eq!(
        replayed, 0,
        "the ring answered a tail subscribe with {replayed} frames; the store's answer will \
         arrive as well and the trace will hold each of them twice"
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::ToCp(TunToCp::TailRequest { .. }))),
        "nothing asked the store: {effects:?}"
    );
}

/// Subscriptions without a tail use the ring: reconnects supply their own cursor, and
/// control replay includes heartbeats that do not belong in the durable trace store.
#[test]
fn a_subscribe_without_a_tail_still_replays_from_the_ring() {
    let keys = Keys::generate();
    let mut hub = Hub::new(8);
    for n in 1..=3 {
        hub.ingest(trace(n));
    }
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: "trace/m1".into(),
            after_seq: 0,
            tail: 0,
        },
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::ToCp(TunToCp::TailRequest { .. }))),
        "a tail-less subscribe went to the store: {effects:?}"
    );
    let seqs: Vec<u64> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::ToClient(ServerMsg::Frame { frame }) => Some(frame.seq),
            _ => None,
        })
        .collect();
    assert_eq!(seqs, vec![1, 2, 3]);
}

#[test]
fn signed_stop_forwards_with_device_identity() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    // Include a signing timestamp, or the boundary refuses the stop as stale before
    // forwarding it.
    let body = signed_body(
        &keys,
        &serde_json::json!({
            "action":"stop","model_id":"m1","nonce":"n1",
            "issued_at": proto::frame::now_ms(),
        }),
    );
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("stop", body),
        },
    );
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { device_id, frame })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(frame.kind, "stop");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn bad_signature_is_rejected_and_not_forwarded() {
    let keys = Keys::generate();
    let attacker = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let body = signed_body(
        &attacker,
        &serde_json::json!({"action":"stop","model_id":"m1"}),
    );
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("stop", body),
        },
    );
    assert!(matches!(
        &effects[..],
        [Effect::ToClient(ServerMsg::Error { .. })]
    ));
}

#[test]
fn chat_forwards_unsigned_and_unknown_kind_errors() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let chat = Frame {
        channel: "chat/m1".into(),
        ..frame("chat", serde_json::json!({"text":"hi"}))
    };
    assert!(matches!(
        &s.handle(&mut hub, ClientMsg::SendFrame { frame: chat })[..],
        [Effect::ToCp(TunToCp::Inbound { .. })]
    ));
    assert!(matches!(
        &s.handle(
            &mut hub,
            ClientMsg::SendFrame {
                frame: frame("trace", serde_json::json!({}))
            }
        )[..],
        [Effect::ToClient(ServerMsg::Error { .. })]
    ));
}

#[test]
fn future_version_frame_from_client_is_rejected() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let future = Frame {
        v: PROTO_V + 1,
        ..frame("chat", serde_json::json!({"text":"hi"}))
    };
    let effects = s.handle(&mut hub, ClientMsg::SendFrame { frame: future });
    assert!(matches!(
        &effects[..],
        [Effect::ToClient(ServerMsg::Error { .. })]
    ));
}

#[test]
fn set_push_subscription_produces_setpush_effect() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SetPushSubscription {
            subscription: r#"{"endpoint":"x"}"#.into(),
        },
    );
    assert!(matches!(
        effects.as_slice(),
        [Effect::SetPush { subscription, .. }] if subscription == r#"{"endpoint":"x"}"#
    ));
}

#[test]
fn a_signed_launch_forwards_with_device_identity() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let body = signed_body(
        &keys,
        &serde_json::json!({
            "action":"launch","path":"/p/new","create":true,"nonce":"n1",
            "issued_at": proto::frame::now_ms(),
        }),
    );
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("launch", body),
        },
    );
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { device_id, frame })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(frame.kind, "launch");
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// Launching starts a process with write authority over a directory, so an
/// unsigned or forged launch must not reach the control plane at all.
#[test]
fn a_launch_signed_by_somebody_else_is_rejected_and_not_forwarded() {
    let keys = Keys::generate();
    let attacker = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let body = signed_body(
        &attacker,
        &serde_json::json!({"action":"launch","path":"/p/new","create":true,"nonce":"n1"}),
    );
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("launch", body),
        },
    );
    match &effects[..] {
        [Effect::ToClient(ServerMsg::Error { message })] => {
            assert!(
                message.contains("invalid signature"),
                "unexpected message: {message}"
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(!effects.iter().any(|e| matches!(e, Effect::ToCp(_))));
}

#[test]
fn a_signed_approval_response_forwards_with_device_identity() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let body = signed_body(
        &keys,
        &serde_json::json!({
            "action":"approval_response","model_id":"m1","request_id":"r1",
            "decision":"allow","nonce":"n1","issued_at": proto::frame::now_ms(),
        }),
    );
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("approval_response", body),
        },
    );
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { device_id, frame })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(frame.kind, "approval_response");
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// Approval authorizes a harness tool, so refuse unsigned responses before forwarding.
/// Check the signature-specific error: accepting any error would also pass if the command
/// became unknown and its signature guard disappeared.
#[test]
fn an_unsigned_approval_response_is_rejected_and_not_forwarded() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame(
                "approval_response",
                serde_json::json!({
                    "action":"approval_response","model_id":"m1","request_id":"r1",
                    "decision":"allow","nonce":"n1"
                }),
            ),
        },
    );
    match &effects[..] {
        [Effect::ToClient(ServerMsg::Error { message })] => {
            assert_eq!(message, "invalid signature on approval_response frame");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(!effects.iter().any(|e| matches!(e, Effect::ToCp(_))));
}

#[test]
fn a_signed_resume_forwards_with_device_identity() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let body = signed_body(
        &keys,
        &serde_json::json!({
            "action":"resume","model_id":"m1","nonce":"n1",
            "issued_at": proto::frame::now_ms(),
        }),
    );
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("resume", body),
        },
    );
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { device_id, frame })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(frame.kind, "resume");
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// Resuming starts a process with write authority over a directory, exactly
/// as a launch does, so an unsigned or forged resume must not reach the
/// control plane at all.
#[test]
fn a_resume_signed_by_somebody_else_is_rejected_and_not_forwarded() {
    let keys = Keys::generate();
    let attacker = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let body = signed_body(
        &attacker,
        &serde_json::json!({"action":"resume","model_id":"m1","nonce":"n1"}),
    );
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("resume", body),
        },
    );
    match &effects[..] {
        [Effect::ToClient(ServerMsg::Error { message })] => {
            assert!(
                message.contains("invalid signature"),
                "unexpected message: {message}"
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(!effects.iter().any(|e| matches!(e, Effect::ToCp(_))));
}

#[test]
fn a_browse_forwards_unsigned() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("browse", serde_json::json!({"path":""})),
        },
    );
    assert!(matches!(
        &effects[..],
        [Effect::ToCp(TunToCp::Inbound { .. })]
    ));
}

/// Reads create no process or writes, so session authentication and enrolment suffice
/// without another signature. The control plane confines reads to the resident's root,
/// which this boundary does not know. Leave path interpretation to its shared `browse.rs`
/// resolver. Duplicating containment logic here would create another place for it to diverge.
#[test]
fn a_read_forwards_unsigned_with_the_sessions_device_identity() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame(
                "read",
                serde_json::json!({
                    "model_id": "m1",
                    "path": "src/main.rs",
                    "offset": 0,
                    "nonce": "n1",
                }),
            ),
        },
    );
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { device_id, frame })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(frame.kind, "read");
            // Preserve the path verbatim for the control-plane resolver.
            assert_eq!(frame.body.as_ref().unwrap()["path"], "src/main.rs");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn a_diagnostics_frame_goes_to_the_control_plane_as_the_session_device() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let sent = frame(
        "diagnostics",
        serde_json::json!({"recording": "x", "device_id": "someone-else"}),
    );
    let effects = send(&mut s, &mut hub, sent.clone());
    assert_eq!(
        effects.len(),
        1,
        "nothing is sent to the client: {effects:?}"
    );
    match &effects[0] {
        Effect::ToCpDroppable(TunToCp::Inbound { device_id, frame }) => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(frame, &sent);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn an_unknown_kind_is_refused_with_the_text_older_servers_send() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(&mut s, &mut hub, frame("later_kind", serde_json::json!({})));
    let expected =
        proto::diagnostics::DIAG_OLDER_SERVER_REFUSAL.replace("diagnostics", "later_kind");
    match &effects[..] {
        [Effect::ToClient(ServerMsg::Error { message })] => assert_eq!(message, &expected),
        other => panic!("unexpected {other:?}"),
    }
}

/// The session uses the Noise session’s device id for unsigned read replies. Taking a
/// recipient from the body would let one phone send file contents to another phone’s
/// session.
#[test]
fn a_read_naming_another_device_is_forwarded_as_the_senders_own() {
    let keys = Keys::generate();
    let victim = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame(
                "read",
                serde_json::json!({
                    "model_id": "m1",
                    "path": "src/main.rs",
                    "nonce": "n1",
                    "device_id": victim.device_id(),
                }),
            ),
        },
    );
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { device_id, .. })] => {
            assert_ne!(
                device_id,
                &victim.device_id(),
                "an unsigned read named its own recipient and the boundary believed it"
            );
            assert_eq!(device_id, &keys.device_id());
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// Check the version gate and exact `read` kind at this boundary. Near-miss kinds detect
/// accidental prefix matching. Enrolment rejection happens earlier in `ws.rs`, before
/// `SessionState` construction, and is covered by `serve.rs`.
#[test]
fn a_read_this_boundary_cannot_admit_reaches_no_control_plane() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let body = serde_json::json!({"model_id":"m1","path":"src/main.rs","nonce":"n1"});
    let future = Frame {
        v: PROTO_V + 1,
        ..frame("read", body.clone())
    };
    assert!(
        matches!(
            &s.handle(&mut hub, ClientMsg::SendFrame { frame: future })[..],
            [Effect::ToClient(ServerMsg::Error { .. })]
        ),
        "a read from a protocol version this server does not speak was admitted"
    );
    for kind in ["read_file", "reader", "readx"] {
        assert!(
            matches!(
                &s.handle(
                    &mut hub,
                    ClientMsg::SendFrame {
                        frame: frame(kind, body.clone())
                    }
                )[..],
                [Effect::ToClient(ServerMsg::Error { .. })]
            ),
            "'{kind}' is not a kind this server admits and it was forwarded anyway"
        );
    }
}

/// This constant pins the nonce width used when `read.rs` budgets serialized file
/// windows. Later response stamping must fit its `MAX_STAMPED_BYTES` placeholders,
/// including the echoed nonce. Keep an independent literal so changing the production
/// bound cannot silently change this test’s expectation.
const MEASURED_NONCE_BOUND: usize = 128;

fn resolve_paths_with_nonce(nonce: &str) -> Frame {
    frame(
        proto::payload::RESOLVE_PATHS,
        serde_json::json!({
            "model_id": "m1",
            "nonce": nonce,
            "candidates": ["src/main.rs:42", "not a path"],
            "device_id": "another-device",
        }),
    )
}

#[test]
fn a_resolve_paths_frame_reaches_the_control_plane_unsigned() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut session = SessionState::new(device(&keys), nonces());
    let request = resolve_paths_with_nonce(&"n".repeat(MEASURED_NONCE_BOUND));
    let effects = session.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: request.clone(),
        },
    );
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { device_id, frame })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(frame, &request, "the request must travel whole");
        }
        other => panic!("the unsigned resolve_paths was not forwarded: {other:?}"),
    }
}

#[test]
fn a_too_wide_resolve_paths_nonce_is_refused() {
    assert_eq!(proto::payload::MAX_NONCE_BYTES, MEASURED_NONCE_BOUND);
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut session = SessionState::new(device(&keys), nonces());
    for nonce in [
        "n".repeat(MEASURED_NONCE_BOUND + 1),
        "é".repeat(MEASURED_NONCE_BOUND / 2 + 1),
        "n".repeat(40 * 1024),
    ] {
        let effects = session.handle(
            &mut hub,
            ClientMsg::SendFrame {
                frame: resolve_paths_with_nonce(&nonce),
            },
        );
        match &effects[..] {
            [Effect::ToClient(ServerMsg::Error { message })] => assert!(
                message.contains("resolve_paths")
                    && message.contains("nonce")
                    && message.contains(&MEASURED_NONCE_BOUND.to_string()),
                "unexpected refusal: {message}"
            ),
            other => panic!("a {}-byte nonce was not refused: {other:?}", nonce.len()),
        }
    }
}

fn finished_children_with_nonce(nonce: &str, ids: Vec<String>) -> Frame {
    frame(
        proto::payload::FINISHED_CHILDREN,
        serde_json::json!({ "nonce": nonce, "ids": ids }),
    )
}

#[test]
fn a_maximal_finished_children_ids_request_fits_and_reaches_the_control_plane_unsigned() {
    assert_eq!(
        proto::payload::MAX_FINISHED_CHILD_NONCE_BYTES,
        proto::payload::MAX_NONCE_BYTES
    );
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut session = SessionState::new(device(&keys), nonces());
    let ids = (0..proto::payload::MAX_FINISHED_CHILD_IDS)
        .map(|_| "\u{1}".repeat(proto::payload::MAX_FINISHED_CHILD_ID_BYTES))
        .collect();
    let request = finished_children_with_nonce(&"\u{1}".repeat(MEASURED_NONCE_BOUND), ids);
    let serialized = serde_json::to_vec(&ClientMsg::SendFrame {
        frame: request.clone(),
    })
    .unwrap();
    assert!(serialized.len() <= proto::frame::MAX_FRAME_BYTES);
    let effects = session.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: request.clone(),
        },
    );
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { device_id, frame })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(frame, &request);
        }
        other => panic!("the unsigned finished_children request was not forwarded: {other:?}"),
    }
}

fn read_with_nonce(nonce: &str) -> Frame {
    frame(
        "read",
        serde_json::json!({
            "model_id": "m1",
            "path": "src/main.rs",
            "offset": 0,
            "nonce": nonce,
        }),
    )
}

/// Window sizing precedes nonce echoing. A wider nonce can enlarge a measured frame past
/// the delivery ceiling: a 40 KiB nonce with a 24 KiB window exceeds it and leaves the
/// phone awaiting an answer. Test both that large case and one byte above the intended
/// bound to detect accidental widening.
#[test]
fn a_read_whose_nonce_is_wider_than_the_window_was_measured_for_is_refused() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    for len in [MEASURED_NONCE_BOUND + 1, 40 * 1024] {
        let effects = s.handle(
            &mut hub,
            ClientMsg::SendFrame {
                frame: read_with_nonce(&"n".repeat(len)),
            },
        );
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::ToCp(_))),
            "a read carrying a {len}-byte nonce reached the control plane"
        );
        assert!(
            matches!(&effects[..], [Effect::ToClient(ServerMsg::Error { .. })]),
            "a read carrying a {len}-byte nonce was answered with {effects:?}"
        );
    }
}

/// The session accepts and preserves a nonce exactly at the limit. Rejection tests
/// alone allow a zero bound, while forwarding with truncation would break answer
/// correlation.
#[test]
fn a_read_whose_nonce_is_exactly_the_bound_is_still_forwarded() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let nonce = "n".repeat(MEASURED_NONCE_BOUND);
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: read_with_nonce(&nonce),
        },
    );
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { device_id, frame })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(
                frame.body.as_ref().unwrap()["nonce"],
                serde_json::Value::String(nonce),
                "a nonce at the bound was edited on its way through the boundary"
            );
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// Nonce-width refusal uses a client error because `RefusedCommand` has no `Read` variant
/// and `RefusalReason` has no length reason. The nonce is still a JSON string, so
/// `WrongType` is inaccurate. Those closed sets are mirrored in the phone. Check the
/// explanatory client response without adding an unsupported trace refusal.
#[test]
fn a_refused_read_says_which_command_and_why() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: read_with_nonce(&"n".repeat(40 * 1024)),
        },
    );
    match &effects[..] {
        [Effect::ToClient(ServerMsg::Error { message })] => {
            // Identify the command, nonce field and allowed width so the operator can
            // distinguish this refusal from other nonce-bearing requests.
            assert!(
                message.contains("read")
                    && message.contains("nonce")
                    && message.contains(&MEASURED_NONCE_BOUND.to_string()),
                "unexpected message: {message}"
            );
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn a_signed_forget_forwards_with_device_identity() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let body = signed_body(
        &keys,
        &serde_json::json!({
            "action":"forget","model_id":"m1","nonce":"n1",
            "issued_at": proto::frame::now_ms(),
        }),
    );
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("forget", body),
        },
    );
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { device_id, frame })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(frame.kind, "forget");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn a_forget_signed_by_somebody_else_is_rejected_and_not_forwarded() {
    let keys = Keys::generate();
    let attacker = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let body = signed_body(
        &attacker,
        &serde_json::json!({"action":"forget","model_id":"m1","nonce":"n1"}),
    );
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("forget", body),
        },
    );
    assert!(matches!(
        &effects[..],
        [Effect::ToClient(ServerMsg::Error { .. })]
    ));
}

/// Notification preferences affect only the session device’s alerts, so Noise
/// authentication and enrolment suffice, as for chat.
#[test]
fn an_unsigned_notify_sets_this_devices_own_opt_in() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("notify", serde_json::json!({"model_id":"m1","on":true})),
        },
    );
    match &effects[..] {
        [Effect::SetNotify {
            device_id,
            model_id,
            on,
        }] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(model_id, "m1");
            assert!(*on);
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// Unsigned `notify` must take its device id from the session. Reading the body’s claimed
/// id would let one device disable another’s alerts.
#[test]
fn a_notify_naming_another_device_still_sets_only_the_senders_own() {
    let keys = Keys::generate();
    let victim = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame(
                "notify",
                serde_json::json!({
                    "model_id": "m1",
                    "on": true,
                    "device_id": victim.device_id(),
                }),
            ),
        },
    );
    match &effects[..] {
        [Effect::SetNotify { device_id, .. }] => {
            assert_ne!(
                device_id,
                &victim.device_id(),
                "an unsigned frame set another device's opt-in by naming it"
            );
            assert_eq!(device_id, &keys.device_id());
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn a_notify_that_turns_it_off_says_so() {
    // Forwarding only opt-ins would leave the operator unable to disable notifications.
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("notify", serde_json::json!({"model_id":"m1","on":false})),
        },
    );
    match &effects[..] {
        [Effect::SetNotify { on: false, .. }] => {}
        other => panic!("unexpected {other:?}"),
    }
}

/// The session rejects a missing model id instead of storing an opt-in under an empty
/// string that names no resident.
#[test]
fn a_notify_with_no_model_is_refused_and_changes_nothing() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("notify", serde_json::json!({"on":true})),
        },
    );
    match &effects[..] {
        [Effect::ToClient(ServerMsg::Error { message })] => {
            assert!(
                message.contains("model_id"),
                "unexpected message: {message}"
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(!effects
        .iter()
        .any(|e| matches!(e, Effect::SetNotify { .. })));
}

/// The session restricts stored opt-ins to valid resident-id syntax. Each new id
/// consumes enrolment-lifetime storage and an atomic registry rewrite.
#[test]
fn a_notify_naming_an_implausible_session_is_refused() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let refused = |s: &mut SessionState, hub: &mut Hub, id: serde_json::Value, why: &str| {
        let effects = s.handle(
            hub,
            ClientMsg::SendFrame {
                frame: frame("notify", serde_json::json!({"model_id": id, "on": true})),
            },
        );
        match &effects[..] {
            [Effect::ToClient(ServerMsg::Error { message })] => {
                assert!(
                    message.contains("model_id"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("{why} was accepted: {other:?}"),
        }
    };
    refused(
        &mut s,
        &mut hub,
        serde_json::json!("a".repeat(129)),
        "an id longer than any real one",
    );
    refused(
        &mut s,
        &mut hub,
        serde_json::json!("../../etc/passwd"),
        "an id full of separators",
    );
    refused(
        &mut s,
        &mut hub,
        serde_json::json!("has space"),
        "an id with a space",
    );
    let ok = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame(
                "notify",
                serde_json::json!({"model_id":"my.proj_2-ab12","on":true}),
            ),
        },
    );
    assert!(matches!(&ok[..], [Effect::SetNotify { .. }]));
}

/// Supply only `id`, `state` and `last_activity` in literal activity rows to exercise
/// defaults for other fields without relying on `ModelRow` serialization.
fn models_frame(ids: &[&str]) -> Frame {
    let rows: Vec<serde_json::Value> = ids
        .iter()
        .map(|id| serde_json::json!({ "id": id, "state": "running", "last_activity": 0 }))
        .collect();
    Frame {
        model_id: None,
        seq: 9,
        ..frame("models", serde_json::json!({ "models": rows }))
    }
}

/// The session bounds opt-ins to ids in the published activity map. Also accept an
/// existing id, or rejecting every notification after map publication could pass the
/// refusal assertion.
#[test]
fn a_notify_naming_a_session_the_activity_map_does_not_have_is_refused() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    hub.ingest(models_frame(&["m2"]));
    let mut s = SessionState::new(device(&keys), nonces());

    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("notify", serde_json::json!({"model_id":"m1","on":true})),
        },
    );
    match &effects[..] {
        [Effect::ToCp(TunToCp::Refused {
            device_id,
            command,
            reason,
            model_id,
            ..
        }), Effect::ToClient(ServerMsg::Error { .. })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(*command, RefusedCommand::Notify);
            assert_eq!(*reason, RefusalReason::UnknownModel);
            assert_eq!(model_id.as_deref(), Some("m1"));
        }
        other => panic!("a notify for a session nobody is running was accepted: {other:?}"),
    }
    assert!(!effects
        .iter()
        .any(|e| matches!(e, Effect::SetNotify { .. })));

    let ok = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("notify", serde_json::json!({"model_id":"m2","on":true})),
        },
    );
    assert!(
        matches!(&ok[..], [Effect::SetNotify { model_id, .. }] if model_id == "m2"),
        "a notify for a running session was refused: {ok:?}"
    );
}

/// The session allows opt-in before the first activity map arrives, including the
/// interval just after launch. An absent map cannot establish that a resident is
/// missing, just as `Unreachable` does not establish `Stopped`.
#[test]
fn a_notify_before_any_activity_map_has_been_published_is_allowed() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame(
                "notify",
                serde_json::json!({"model_id":"brand-new","on":true}),
            ),
        },
    );
    assert!(
        matches!(&effects[..], [Effect::SetNotify { model_id, .. }] if model_id == "brand-new"),
        "a notify sent before the first map was refused: {effects:?}"
    );
}

/// Attribute refused notifications to the session device and the requested model. A claimed
/// device id in the body must not create a trace record attributed to another phone.
#[test]
fn a_refused_notify_is_still_reported_against_the_sending_device() {
    let keys = Keys::generate();
    let victim = Keys::generate();
    let mut hub = Hub::new(16);
    hub.ingest(models_frame(&["m2"]));
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame(
                "notify",
                serde_json::json!({
                    "model_id": "m1",
                    "on": true,
                    "device_id": victim.device_id(),
                }),
            ),
        },
    );
    let addressed = effects
        .iter()
        .find_map(|e| match e {
            Effect::ToCp(TunToCp::Refused { device_id, .. }) => Some(device_id),
            _ => None,
        })
        .expect("a refused notify writes a record");
    assert_eq!(addressed, &keys.device_id());
    assert_ne!(addressed, &victim.device_id());
}

/// Return persisted device-specific opt-ins on control subscription. Phones may choose
/// different session alerts, and a reinstalled app has no local preference state to rely
/// on.
#[test]
fn subscribing_to_control_is_told_which_sessions_notify_this_device() {
    let keys = Keys::generate();
    let mut hub = Hub::new(8);
    let mut dev = device(&keys);
    dev.notify_models = ["m2", "m1"].iter().map(|s| s.to_string()).collect();
    let mut s = SessionState::new(dev, nonces());

    let effects = s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: "control".into(),
            after_seq: LIVE,
            tail: 0,
        },
    );

    let states: Vec<&Frame> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::ToClient(ServerMsg::Frame { frame }) if frame.kind == "notify_state" => {
                Some(frame)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        states.len(),
        1,
        "a device subscribing to control was sent {} opt-in states, so its bell is a guess",
        states.len()
    );
    assert_eq!(
        states[0].body.as_ref().unwrap()["models"],
        serde_json::json!(["m1", "m2"]),
        "the opt-ins have to arrive in a stable order, or an app comparing them redraws under the user"
    );
    // A synthetic state answer must use sequence zero, or it could hide a real frame behind
    // an invented stream position.
    assert_eq!(states[0].seq, 0);
}

/// Return opt-in state only on control subscriptions. Trace subscriptions may be numerous
/// and do not define the notification controls.
#[test]
fn subscribing_to_a_trace_is_not_told_about_opt_ins() {
    let keys = Keys::generate();
    let mut hub = Hub::new(8);
    let mut dev = device(&keys);
    dev.notify_models = ["m1".to_string()].into_iter().collect();
    let mut s = SessionState::new(dev, nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: "trace/m1".into(),
            after_seq: LIVE,
            tail: 0,
        },
    );
    assert!(
        effects.is_empty(),
        "a live trace subscription replayed {effects:?}"
    );
}

/// Resubscription on reconnect must return the updated preference, not the state from
/// before the device changed it.
#[test]
fn a_resubscribe_after_a_change_reflects_the_change() {
    let keys = Keys::generate();
    let mut hub = Hub::new(8);
    let mut s = SessionState::new(device(&keys), nonces());
    s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("notify", serde_json::json!({"model_id":"m1","on":true})),
        },
    );
    let effects = s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: "control".into(),
            after_seq: LIVE,
            tail: 0,
        },
    );
    let state = effects
        .iter()
        .find_map(|e| match e {
            Effect::ToClient(ServerMsg::Frame { frame }) if frame.kind == "notify_state" => {
                Some(frame)
            }
            _ => None,
        })
        .expect("a control subscription carries the opt-in state");
    assert_eq!(
        state.body.as_ref().unwrap()["models"],
        serde_json::json!(["m1"])
    );
}

#[test]
fn range_request_carries_device_id() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::RangeRequest {
            channel: "trace/m1".into(),
            from_seq: 3,
            to_seq: 7,
            from_part: 0,
            rid: Some(5),
        },
    );
    assert!(matches!(
        &effects[..],
        [Effect::RangeToCp {
            msg: TunToCp::RangeRequest {
                from_seq: 3,
                to_seq: 7,
                ..
            },
            rid: Some(5),
        }]
    ));
}

#[test]
fn a_subscriber_is_sent_every_piece_of_a_split_record() {
    let keys = Keys::generate();
    let mut hub = Hub::new(8);
    let mut s = SessionState::new(device(&keys), nonces());
    s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: "trace/m1".into(),
            after_seq: LIVE,
            tail: 0,
        },
    );
    let sent: Vec<u32> = (0..3u32)
        .filter(|&part| {
            let mut fr = trace(4);
            fr.seq = 9;
            fr.part = Some(part);
            fr.parts = Some(3);
            s.on_live(&fr)
        })
        .collect();
    // Every part is needed to reassemble and render a split record.
    assert_eq!(sent, vec![0, 1, 2]);
}

// The system daemon cannot write the control plane’s trace or acquire its registry lock.
// Reject malformed commands here and send a typed `TunToCp::Refused` description for
// control-plane recording. These tests pin that description’s wire shape.

use proto::link::{RefusalReason, RefusedCommand};

/// These constants pin command and reason spellings independently of their
/// serialization accessors.
const EVERY_COMMAND: [RefusedCommand; 9] = [
    RefusedCommand::Stop,
    RefusedCommand::ApprovalResponse,
    RefusedCommand::Launch,
    RefusedCommand::Resume,
    RefusedCommand::Forget,
    RefusedCommand::Chat,
    RefusedCommand::Notify,
    RefusedCommand::DeployResponse,
    RefusedCommand::DeployEnroll,
];

const EVERY_REASON: [RefusalReason; 8] = [
    RefusalReason::MissingField,
    RefusalReason::WrongType,
    RefusalReason::UnknownField,
    RefusalReason::UnknownAction,
    RefusalReason::Malformed,
    RefusalReason::UnknownModel,
    RefusalReason::Stale,
    RefusalReason::Replayed,
];

#[test]
fn a_refusal_has_a_stable_tagged_shape() {
    let s = serde_json::to_string(&TunToCp::Refused {
        device_id: "d1".into(),
        command: RefusedCommand::Stop,
        reason: RefusalReason::MissingField,
        model_id: Some("m1".into()),
        nonce: None,
    })
    .unwrap();
    assert_eq!(
        s,
        r#"{"op":"refused","device_id":"d1","command":"stop","reason":"missing_field","model_id":"m1"}"#
    );

    // A null model id leaves refusal placement to the control plane when no valid session
    // id was supplied.
    let none = serde_json::to_string(&TunToCp::Refused {
        device_id: "d1".into(),
        command: RefusedCommand::Launch,
        reason: RefusalReason::Malformed,
        model_id: None,
        nonce: None,
    })
    .unwrap();
    assert_eq!(
        none,
        r#"{"op":"refused","device_id":"d1","command":"launch","reason":"malformed","model_id":null}"#
    );
}

#[test]
fn a_refusal_roundtrips_over_the_link() {
    let sent = TunToCp::Refused {
        device_id: "d1".into(),
        command: RefusedCommand::Notify,
        reason: RefusalReason::WrongType,
        model_id: Some("m1".into()),
        nonce: None,
    };
    let back: TunToCp = serde_json::from_str(&serde_json::to_string(&sent).unwrap()).unwrap();
    assert_eq!(back, sent);
}

/// Refusal words persist in durable traces and must remain stable across Rust renames.
/// Require serialization and `as_wire` to agree, then compare with independent literal
/// spellings.
#[test]
fn every_refusal_word_is_the_word_it_serializes_as() {
    for c in EVERY_COMMAND {
        let json = serde_json::to_value(c).unwrap();
        assert_eq!(json.as_str(), Some(c.as_wire()), "command {c:?}");
    }
    for r in EVERY_REASON {
        let json = serde_json::to_value(r).unwrap();
        assert_eq!(json.as_str(), Some(r.as_wire()), "reason {r:?}");
    }

    // Literal expectations make protocol renames explicit rather than silently changing
    // stored trace vocabulary.
    let commands: Vec<&str> = EVERY_COMMAND.iter().map(|c| c.as_wire()).collect();
    assert_eq!(
        commands,
        [
            "stop",
            "approval_response",
            "launch",
            "resume",
            "forget",
            "chat",
            "notify",
            "deploy_response",
            "deploy_enroll"
        ]
    );
    let reasons: Vec<&str> = EVERY_REASON.iter().map(|r| r.as_wire()).collect();
    assert_eq!(
        reasons,
        [
            "missing_field",
            "wrong_type",
            "unknown_field",
            "unknown_action",
            "malformed",
            "unknown_model",
            "stale",
            "replayed"
        ]
    );
}

/// The refusal restricts command and reason to closed enums. Free-form strings could
/// copy rejected payload text into the operator’s trace.
#[test]
fn a_refusal_cannot_carry_free_text_from_the_frame_it_refused() {
    let hostile = r#"<script>alert(1)</script>"#;
    let good = r#"{"op":"refused","device_id":"d1","command":"stop","reason":"missing_field","model_id":null}"#;
    assert!(
        serde_json::from_str::<TunToCp>(good).is_ok(),
        "the well-formed refusal this test mutates must itself parse"
    );
    for (field, word) in [("command", "stop"), ("reason", "missing_field")] {
        let json = good.replace(
            &format!(r#""{field}":"{word}""#),
            &format!(r#""{field}":"{hostile}""#),
        );
        assert_ne!(json, good, "the {field} substitution did not apply");
        let parsed = serde_json::from_str::<TunToCp>(&json);
        assert!(
            parsed.is_err(),
            "{field} accepted arbitrary text: {parsed:?}"
        );
    }
}

/// Trace refusal attribution must use the session device id. Accepting a frame-supplied id
/// would let one enrolled phone author a refusal record attributed to another.
#[test]
fn a_refusal_names_the_device_from_the_session() {
    let refusal = TunToCp::Refused {
        device_id: "from-the-session".into(),
        command: RefusedCommand::Stop,
        reason: RefusalReason::UnknownField,
        model_id: None,
        nonce: None,
    };
    match refusal {
        TunToCp::Refused { device_id, .. } => assert_eq!(device_id, "from-the-session"),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

// Parse signed bytes with the same action types as the control plane. Malformed payloads
// stop here, while typed refusal descriptions reach the control plane for trace recording.

// Signatures establish signer and byte integrity, but do not bound replay time or count.
// Check freshness and durable nonce spending separately. This file has no tracing
// subscriber, so it does not assert the warning for an unstamped command. The walkthrough
// checks that warning in the real server log.

fn stop_payload(nonce: &str, issued_at: u64) -> serde_json::Value {
    serde_json::json!({
        "action": "stop",
        "model_id": "m1",
        "nonce": nonce,
        "issued_at": issued_at,
    })
}

/// The helper requires exactly one forwarded command and no simultaneous refusal. A
/// command forwarded while reported refused would execute despite the trace claiming
/// rejection.
fn only_forwarded(effects: &[Effect]) -> &Frame {
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::ToCp(TunToCp::Refused { .. }))),
        "a command was refused as well as carried out: {effects:?}"
    );
    let mut found = None;
    for e in effects {
        if let Effect::ToCp(TunToCp::Inbound { frame, .. }) = e {
            assert!(
                found.is_none(),
                "one frame was forwarded twice: {effects:?}"
            );
            found = Some(frame);
        }
    }
    found.unwrap_or_else(|| panic!("nothing was carried out: {effects:?}"))
}

#[test]
fn a_signed_stop_from_before_the_freshness_window_is_refused() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let six_minutes_ago = proto::frame::now_ms() - 6 * 60 * 1000;
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "stop", stop_payload("n1", six_minutes_ago)),
    );
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::Stop);
    assert_eq!(
        reason,
        RefusalReason::Stale,
        "a stop signed six minutes ago was carried out"
    );
}

/// The session treats absent `issued_at` as `RefusalReason::Stale`: the signature alone
/// cannot establish when the stop was signed. Reuse the existing refusal vocabulary.
#[test]
fn a_signed_stop_with_no_issued_at_is_refused_as_stale() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "stop",
            serde_json::json!({"action":"stop","model_id":"m1","nonce":"n1"}),
        ),
    );
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::Stop);
    assert_eq!(
        reason,
        RefusalReason::Stale,
        "a stop that would not say when it was signed was carried out"
    );
}

/// Refuse missing timestamps before nonce spending so an updated app can use a nonce that
/// was present in a refused command.
#[test]
fn an_unstamped_stop_spends_no_nonce() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "stop",
            serde_json::json!({"action":"stop","model_id":"m1","nonce":"n1"}),
        ),
    );
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "stop", stop_payload("n1", proto::frame::now_ms())),
    );
    assert_eq!(only_forwarded(&effects).kind, "stop");
}

#[test]
fn the_same_signed_stop_sent_twice_is_carried_out_once() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let payload = stop_payload("n1", proto::frame::now_ms());
    let first = send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "stop", payload.clone()),
    );
    assert_eq!(only_forwarded(&first).kind, "stop");

    let second = send(&mut s, &mut hub, signed_frame(&keys, "stop", payload));
    let (_, command, reason, _) = only_refusal(&second);
    assert_eq!(command, RefusedCommand::Stop);
    assert_eq!(reason, RefusalReason::Replayed);
}

/// Scope nonce spending by device so one enrolled phone cannot consume another phone’s next
/// nonce.
#[test]
fn one_devices_nonce_does_not_spend_anothers() {
    let dir = tempfile::tempdir().unwrap();
    let log = std::sync::Arc::new(
        proto::freshness::NonceLog::open(
            &dir.path().join("nonces.log"),
            proto::freshness::FRESHNESS_WINDOW_MS,
        )
        .unwrap(),
    );
    let mut hub = Hub::new(16);
    let payload = stop_payload("shared", proto::frame::now_ms());

    let one = Keys::generate();
    let mut s1 = SessionState::new(device(&one), log.clone());
    assert_eq!(
        only_forwarded(&send(
            &mut s1,
            &mut hub,
            signed_frame(&one, "stop", payload.clone())
        ))
        .kind,
        "stop"
    );

    let two = Keys::generate();
    let mut s2 = SessionState::new(device(&two), log);
    assert_eq!(
        only_forwarded(&send(
            &mut s2,
            &mut hub,
            signed_frame(&two, "stop", payload)
        ))
        .kind,
        "stop",
        "a second device's stop was refused because another device had used that nonce"
    );
}

/// Persist spent nonces across daemon restarts, including deploys, or captured commands
/// become replayable again. Drop the first `NonceLog` before reopening its path to exclude
/// a process-shared set that never writes to disk.
#[test]
fn a_stop_replayed_after_a_restart_is_still_refused() {
    let keys = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonces.log");
    let payload = stop_payload("n1", proto::frame::now_ms());
    let mut hub = Hub::new(16);
    {
        let log = std::sync::Arc::new(
            proto::freshness::NonceLog::open(&path, proto::freshness::FRESHNESS_WINDOW_MS).unwrap(),
        );
        let mut s = SessionState::new(device(&keys), log);
        assert_eq!(
            only_forwarded(&send(
                &mut s,
                &mut hub,
                signed_frame(&keys, "stop", payload.clone())
            ))
            .kind,
            "stop"
        );
    }
    let reopened = std::sync::Arc::new(
        proto::freshness::NonceLog::open(&path, proto::freshness::FRESHNESS_WINDOW_MS).unwrap(),
    );
    let mut s = SessionState::new(device(&keys), reopened);
    let (_, _, reason, _) = only_refusal(&send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "stop", payload),
    ));
    assert_eq!(
        reason,
        RefusalReason::Replayed,
        "a command spent before the restart was carried out again after it"
    );
}

/// The session rejects a signed-action/frame-kind mismatch before spending its nonce.
/// Otherwise a re-kinded copy could consume the nonce before the authorized command
/// arrives.
#[test]
fn a_command_refused_before_it_ran_leaves_its_nonce_unspent() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let payload = stop_payload("n1", proto::frame::now_ms());

    let rekinded = send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "forget", payload.clone()),
    );
    assert_eq!(only_refusal(&rekinded).2, RefusalReason::UnknownAction);

    let honest = send(&mut s, &mut hub, signed_frame(&keys, "stop", payload));
    assert_eq!(
        only_forwarded(&honest).kind,
        "stop",
        "the re-kinded copy spent the nonce the real command needed"
    );
}

fn signed_frame(keys: &Keys, kind: &str, payload: serde_json::Value) -> Frame {
    frame(kind, signed_body(keys, &payload))
}

fn send(s: &mut SessionState, hub: &mut Hub, frame: Frame) -> Vec<Effect> {
    s.handle(hub, ClientMsg::SendFrame { frame })
}

/// The helper requires exactly one refusal and no forwarded command. A refusal that
/// also forwards would execute the malformed command while recording that it was
/// rejected.
fn only_refusal(effects: &[Effect]) -> (&str, RefusedCommand, RefusalReason, Option<&str>) {
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::ToCp(TunToCp::Inbound { .. }))),
        "a refused command was handed onward anyway: {effects:?}"
    );
    let mut found = None;
    for e in effects {
        if let Effect::ToCp(TunToCp::Refused {
            device_id,
            command,
            reason,
            model_id,
            ..
        }) = e
        {
            assert!(
                found.is_none(),
                "one frame produced two refusals: {effects:?}"
            );
            found = Some((device_id.as_str(), *command, *reason, model_id.as_deref()));
        }
    }
    found.unwrap_or_else(|| panic!("nothing reported a refusal: {effects:?}"))
}

/// The session requires the stop target inside signed bytes. A valid signature without
/// a target must not fall back to unsigned `frame.model_id`, which could be changed in
/// transit to target another resident.
#[test]
fn a_signed_stop_with_no_target_inside_the_signature_is_refused_and_reported() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "stop",
            serde_json::json!({"action":"stop","nonce":"n1"}),
        ),
    );
    let (device_id, command, reason, model_id) = only_refusal(&effects);
    assert_eq!(device_id, keys.device_id());
    assert_eq!(command, RefusedCommand::Stop);
    assert_eq!(reason, RefusalReason::MissingField);
    // Use the unsigned envelope id only to place the refusal record, never to complete the
    // missing signed target.
    assert_eq!(model_id, Some("m1"));
}

/// Classify malformed signed payloads precisely because their reason words persist in
/// diagnostic traces.
#[test]
fn each_kind_of_malformed_signed_payload_is_reported_under_its_own_reason() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    for (payload, kind, command, reason, why) in [
        (
            serde_json::json!({"action":"forget","nonce":"n1"}),
            "forget",
            RefusedCommand::Forget,
            RefusalReason::MissingField,
            "a forget with no target",
        ),
        (
            serde_json::json!({"action":"launch","path":"/p","create":"true","nonce":"n1"}),
            "launch",
            RefusedCommand::Launch,
            RefusalReason::WrongType,
            "the string \"true\" where a flag was required",
        ),
        (
            serde_json::json!({"action":"stop","model_id":"m1","mode":"pause","nonce":"n1"}),
            "stop",
            RefusedCommand::Stop,
            RefusalReason::WrongType,
            "a stop mode this server does not have",
        ),
        (
            serde_json::json!({"action":"resume","model_id":"m1","fresh":true,"nonce":"n1"}),
            "resume",
            RefusedCommand::Resume,
            RefusalReason::UnknownField,
            "a field the signer wrote and this server would have ignored",
        ),
        (
            serde_json::json!({"action":"reboot","nonce":"n1"}),
            "stop",
            RefusedCommand::Stop,
            RefusalReason::UnknownAction,
            "an action this server does not have",
        ),
        (
            serde_json::json!({"model_id":"m1","nonce":"n1"}),
            "stop",
            RefusedCommand::Stop,
            RefusalReason::MissingField,
            "a payload naming no action at all",
        ),
        (
            serde_json::json!("stop"),
            "stop",
            RefusedCommand::Stop,
            RefusalReason::Malformed,
            "signed bytes that are not an object",
        ),
    ] {
        let effects = send(&mut s, &mut hub, signed_frame(&keys, kind, payload));
        let (_, got_command, got_reason, _) = only_refusal(&effects);
        assert_eq!(got_command, command, "{why}");
        assert_eq!(got_reason, reason, "{why}");
    }
}

/// The session requires the signed payload action to match the frame kind before
/// forwarding. The unsigned envelope cannot authorize a different operation, even
/// though the control plane rechecks the mismatch.
#[test]
fn a_payload_signed_for_one_action_cannot_be_re_kinded_into_another() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "stop",
            serde_json::json!({"action":"forget","model_id":"m1","nonce":"n1"}),
        ),
    );
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(
        command,
        RefusedCommand::Stop,
        "the refusal names the command the frame claimed to be"
    );
    assert_eq!(reason, RefusalReason::UnknownAction);
}

/// The session rejects both compact-to-model-switch and model-switch-to-compact
/// mismatches. One would change subsequent model use and the other would discard
/// conversation context without authorization. Removing `kind.accepts(&action)` or
/// making `SignedAction::SetHarnessModel::name` return `"compact"` forwards a
/// mismatched command and fails `only_refusal`.
#[test]
fn a_payload_signed_for_one_action_cannot_be_re_kinded_into_a_model_switch() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());

    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "set_harness_model",
            serde_json::json!({"action":"compact","model_id":"m1","nonce":"n1"}),
        ),
    );
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(
        command,
        RefusedCommand::SetHarnessModel,
        "the refusal names the command the frame claimed to be"
    );
    assert_eq!(reason, RefusalReason::UnknownAction);

    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "compact",
            serde_json::json!({"action":"set_harness_model","model_id":"m1",
                               "harness_model":"sonnet","nonce":"n1"}),
        ),
    );
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::Compact);
    assert_eq!(reason, RefusalReason::UnknownAction);
}

/// An extra signed `device_id` is an unknown field. Refuse it while attributing the record
/// to the session device, never the claimed device.
#[test]
fn a_refusal_names_the_sending_device_and_not_one_the_payload_claims() {
    let keys = Keys::generate();
    let victim = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "forget",
            serde_json::json!({
                "action":"forget","model_id":"m1","nonce":"n1",
                "device_id": victim.device_id(),
            }),
        ),
    );
    let (device_id, _, reason, _) = only_refusal(&effects);
    assert_eq!(reason, RefusalReason::UnknownField);
    assert_ne!(
        device_id,
        victim.device_id(),
        "a refusal was attributed to the device the payload named"
    );
    assert_eq!(device_id, keys.device_id());
}

/// Validate the unsigned envelope’s model-id syntax before placing a refusal. If invalid,
/// send no session id and let the control plane choose placement rather than accepting an
/// arbitrary channel name.
#[test]
fn a_refusal_carries_no_session_it_cannot_vouch_for_the_shape_of() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let malformed = serde_json::json!({"action":"stop","nonce":"n1"});
    for (envelope, expected, why) in [
        (Some("../../etc/passwd"), None, "a path where an id belongs"),
        (Some("has space"), None, "an id with a space"),
        (Some(""), None, "an empty id"),
        (Some("tunel-91bb"), Some("tunel-91bb"), "a real id"),
        (None, None, "a frame naming no session"),
    ] {
        let mut fr = signed_frame(&keys, "stop", malformed.clone());
        fr.model_id = envelope.map(str::to_string);
        let effects = send(&mut s, &mut hub, fr);
        let (_, _, _, model_id) = only_refusal(&effects);
        assert_eq!(model_id, expected, "{why}");
    }
}

/// Send a typed refusal without copying the rejected payload or parser error text into
/// effects beyond this boundary.
#[test]
fn a_refused_frame_itself_travels_no_further() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "launch",
            // Use the unknown field name as the marker because parser errors quote keys
            // rather than their values.
            serde_json::json!({"action":"launch","nonce":"n1","hunter2":{"secret":true}}),
        ),
    );
    // Check every effect for marker leakage, including accidental forwarding or copied
    // parser diagnostics, before validating the refusal shape.
    let produced = format!("{effects:?}");
    assert!(
        !produced.contains("hunter2"),
        "the refused payload's own bytes travelled with the refusal: {produced}"
    );
    only_refusal(&effects);
}

/// Strict parsing must still admit valid app commands, including Stop. Check control-plane
/// `Inbound` dispatch and the separate `OpenApp` route. Deploy commands instead use
/// `Effect::ToUpdater` and have their own tests. Assign a unique nonce per row before
/// signing: nonce spending is per device, so the repeated literal `n1` would turn
/// subsequent commands into replays regardless of command kind.
#[test]
fn every_well_formed_signed_command_still_reaches_the_control_plane() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces())
        .for_connection(7, "https://10.7.0.1:8443".to_string());
    for (n, (kind, mut payload)) in [
        (
            "stop",
            serde_json::json!({"action":"stop","model_id":"m1","mode":"stop","nonce":"n1"}),
        ),
        (
            "stop",
            serde_json::json!({"action":"stop","model_id":"m1","nonce":"n1"}),
        ),
        (
            "approval_response",
            serde_json::json!({"action":"approval_response","model_id":"m1","request_id":"r1",
                               "decision":"answer","reply":"the second one","nonce":"n1"}),
        ),
        (
            "launch",
            serde_json::json!({"action":"launch","path":"/p/new","create":true,"nonce":"n1"}),
        ),
        (
            "resume",
            serde_json::json!({"action":"resume","model_id":"m1","prompt":"carry on","nonce":"n1"}),
        ),
        (
            "forget",
            serde_json::json!({"action":"forget","model_id":"m1","nonce":"n1"}),
        ),
        (
            "cancel_native",
            serde_json::json!({"action":"cancel_native","model_id":"native-0123456789abcdef",
                               "native_generation":4,"nonce":"n1"}),
        ),
        (
            "forget_many",
            serde_json::json!({"action":"forget_many","model_ids":["m1","m2"],"nonce":"n1"}),
        ),
        (
            "preview",
            serde_json::json!({"action":"preview","model_id":"m1","path":"docs/report.pdf","nonce":"n1"}),
        ),
        (
            "compact",
            serde_json::json!({"action":"compact","model_id":"m1","nonce":"n1"}),
        ),
        (
            "set_harness_model",
            serde_json::json!({"action":"set_harness_model","model_id":"m1",
                               "harness_model":"sonnet","nonce":"n1"}),
        ),
        (
            "usage_limits",
            serde_json::json!({"action":"usage_limits","nonce":"n1"}),
        ),
        (
            "open_app",
            serde_json::json!({"action":"open_app","model_id":"m1","path":"site",
                               "screen":"0123456789abcdef0123456789abcdef","nonce":"n1"}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        payload["nonce"] = serde_json::json!(format!("n{n}"));
        // Stamp each valid payload so freshness validation does not reject it before
        // dispatch.
        payload["issued_at"] = serde_json::json!(proto::frame::now_ms());
        let effects = send(&mut s, &mut hub, signed_frame(&keys, kind, payload.clone()));
        match &effects[..] {
            [Effect::ToCp(TunToCp::Inbound { device_id, frame })] => {
                assert_ne!(kind, "open_app", "an open is its own message");
                assert_eq!(device_id, &keys.device_id());
                assert_eq!(frame.kind, kind);
            }
            // App ownership follows the opening connection, and the control plane derives
            // the app origin from the tunnel origin.
            [Effect::ToCp(TunToCp::OpenApp {
                device_id,
                conn,
                frame,
                tunel_origin,
            })] => {
                assert_eq!(kind, "open_app");
                assert_eq!(device_id, &keys.device_id());
                assert_eq!(*conn, 7);
                assert_eq!(tunel_origin, "https://10.7.0.1:8443");
                assert_eq!(frame.kind, kind);
            }
            other => panic!("{payload} was not forwarded: {other:?}"),
        }
    }
}

fn open_app_payload(at: u64) -> serde_json::Value {
    serde_json::json!({
        "action":"open_app", "model_id":"m1", "path":"site",
        "screen":"0123456789abcdef0123456789abcdef", "nonce":"o-1", "issued_at":at
    })
}

#[test]
fn an_unsigned_open_app_is_refused() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let now = proto::frame::now_ms();
    for unsigned in [
        frame("open_app", open_app_payload(now)),
        signed_frame(&Keys::generate(), "open_app", open_app_payload(now)),
    ] {
        let effects = send(&mut s, &mut hub, unsigned);
        assert!(
            matches!(&effects[..], [Effect::ToClient(ServerMsg::Error { .. })]),
            "an open_app that was not signed by the enrolled key was acted on: {effects:?}"
        );
    }
}

#[test]
fn an_open_app_is_fresh_single_use_and_not_re_kindable() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let now = proto::frame::now_ms();
    let stale = send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "open_app", open_app_payload(0)),
    );
    let (_, command, reason, _) = only_refusal(&stale);
    assert_eq!(
        (command, reason),
        (RefusedCommand::OpenApp, RefusalReason::Stale)
    );
    let rekinded = send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "preview", open_app_payload(now)),
    );
    let (_, command, reason, _) = only_refusal(&rekinded);
    assert_eq!(
        (command, reason),
        (RefusedCommand::Preview, RefusalReason::UnknownAction)
    );
    let original = signed_frame(&keys, "open_app", open_app_payload(now));
    let first = send(&mut s, &mut hub, original.clone());
    assert!(matches!(
        &first[..],
        [Effect::ToCp(TunToCp::OpenApp { .. })]
    ));
    let replay = send(&mut s, &mut hub, original);
    let (_, command, reason, _) = only_refusal(&replay);
    assert_eq!(
        (command, reason),
        (RefusedCommand::OpenApp, RefusalReason::Replayed)
    );
}

#[test]
fn close_app_reaches_the_control_plane_unsigned_with_its_connection() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces())
        .for_connection(9, "https://10.7.0.1:8443".to_string());
    let body = serde_json::json!({
        "model_id":"m1", "path":"site", "screen":"0123456789abcdef0123456789abcdef"
    });
    let sent = frame("close_app", body);
    let effects = send(&mut s, &mut hub, sent.clone());
    match &effects[..] {
        [Effect::ToCp(TunToCp::CloseApp {
            device_id,
            conn,
            frame,
        })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(*conn, 9);
            assert_eq!(frame, &sent);
        }
        other => panic!("a close_app was not forwarded with its connection: {other:?}"),
    }
}

#[test]
fn a_close_app_naming_no_screen_is_answered_not_forwarded() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    for body in [
        serde_json::json!({"model_id":"m1","path":"site"}),
        serde_json::json!({"model_id":"m1","path":"site","screen":""}),
        serde_json::json!("nonsense"),
    ] {
        let effects = send(&mut s, &mut hub, frame("close_app", body.clone()));
        assert!(
            matches!(&effects[..], [Effect::ToClient(ServerMsg::Error { .. })]),
            "{body} was forwarded: {effects:?}"
        );
    }
}

#[test]
fn cancel_native_and_forget_many_require_the_enrolled_signing_key() {
    let keys = Keys::generate();
    let attacker = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());

    for (kind, payload) in [
        (
            "cancel_native",
            serde_json::json!({"action":"cancel_native","model_id":"native-0123456789abcdef",
                "native_generation":4,"nonce":"forged-cancel","issued_at":proto::frame::now_ms()}),
        ),
        (
            "forget_many",
            serde_json::json!({"action":"forget_many","model_ids":["m1","m2"],
                "nonce":"forged-forget-many","issued_at":proto::frame::now_ms()}),
        ),
    ] {
        let effects = send(&mut s, &mut hub, signed_frame(&attacker, kind, payload));
        assert!(
            matches!(&effects[..], [Effect::ToClient(ServerMsg::Error { message })]
                if message.contains("invalid signature")),
            "{kind} from another key was not rejected as an invalid signature: {effects:?}"
        );
    }
}

#[test]
fn cancel_native_and_forget_many_enforce_freshness_and_single_use_nonces() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());

    for (kind, mut payload) in [
        (
            "cancel_native",
            serde_json::json!({"action":"cancel_native","model_id":"native-0123456789abcdef",
                "native_generation":4,"nonce":"cancel-freshness"}),
        ),
        (
            "forget_many",
            serde_json::json!({"action":"forget_many","model_ids":["m1","m2"],
                "nonce":"forget-many-freshness"}),
        ),
    ] {
        let mut unstamped = payload.clone();
        unstamped
            .as_object_mut()
            .expect("signed action fixture is an object")
            .remove("issued_at");
        let unstamped = send(&mut s, &mut hub, signed_frame(&keys, kind, unstamped));
        let (_, command, reason, _) = only_refusal(&unstamped);
        assert_eq!(command.as_wire(), kind);
        assert_eq!(reason, RefusalReason::Stale);

        payload["issued_at"] = serde_json::json!(proto::frame::now_ms() - 6 * 60 * 1000);
        let stale = send(&mut s, &mut hub, signed_frame(&keys, kind, payload.clone()));
        let (_, command, reason, _) = only_refusal(&stale);
        assert_eq!(command.as_wire(), kind);
        assert_eq!(reason, RefusalReason::Stale);

        payload["issued_at"] = serde_json::json!(proto::frame::now_ms());
        let first = send(&mut s, &mut hub, signed_frame(&keys, kind, payload.clone()));
        assert_eq!(only_forwarded(&first).kind, kind);
        let replay = send(&mut s, &mut hub, signed_frame(&keys, kind, payload));
        let (_, command, reason, _) = only_refusal(&replay);
        assert_eq!(command.as_wire(), kind);
        assert_eq!(reason, RefusalReason::Replayed);
    }
}

#[test]
fn cancel_native_and_forget_many_payloads_cannot_be_re_kinded() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let issued_at = proto::frame::now_ms();

    for (frame_kind, signed_payload) in [
        (
            "forget_many",
            serde_json::json!({"action":"cancel_native","model_id":"native-0123456789abcdef",
                "native_generation":4,"nonce":"cancel-rekind","issued_at":issued_at}),
        ),
        (
            "cancel_native",
            serde_json::json!({"action":"forget_many","model_ids":["m1","m2"],
                "nonce":"forget-many-rekind","issued_at":issued_at}),
        ),
    ] {
        let effects = send(
            &mut s,
            &mut hub,
            signed_frame(&keys, frame_kind, signed_payload),
        );
        let (_, command, reason, _) = only_refusal(&effects);
        assert_eq!(command.as_wire(), frame_kind);
        assert_eq!(reason, RefusalReason::UnknownAction);
    }
}

#[test]
fn forget_many_empty_and_oversized_lists_are_refused_at_the_signed_boundary() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let oversized = (0..=proto::action::MAX_FORGET_MANY)
        .map(|index| serde_json::Value::String(format!("m{index}")))
        .collect::<Vec<_>>();

    for (label, model_ids) in [
        ("empty", serde_json::json!([])),
        ("oversized", serde_json::Value::Array(oversized)),
    ] {
        let effects = send(
            &mut s,
            &mut hub,
            signed_frame(
                &keys,
                "forget_many",
                serde_json::json!({
                    "action":"forget_many",
                    "model_ids":model_ids,
                    "nonce":format!("forget-many-{label}"),
                    "issued_at":proto::frame::now_ms()
                }),
            ),
        );
        let (_, command, _, _) = only_refusal(&effects);
        assert_eq!(command, RefusedCommand::ForgetMany, "{label} list");
    }
}

/// The maximum bulk-forget request with maximum-length ids and nonce must fit one transport
/// frame. Otherwise the boundary could admit a request the phone cannot send.
#[test]
fn forget_many_at_the_ceiling_with_the_longest_ids_fits_one_frame_and_is_forwarded() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let model_ids = (0..proto::action::MAX_FORGET_MANY)
        .map(|index| {
            let id = format!(
                "{index:0>width$}",
                width = tunneld::registry::MAX_MODEL_ID_LEN
            );
            assert!(
                tunneld::registry::valid_model_id(&id),
                "{id} is not a valid id"
            );
            id
        })
        .collect::<Vec<_>>();
    let frame = signed_frame(
        &keys,
        "forget_many",
        serde_json::json!({
            "action":"forget_many",
            "model_ids":model_ids,
            "nonce":"n".repeat(proto::payload::MAX_NONCE_BYTES),
            "issued_at":proto::frame::now_ms()
        }),
    );
    let sent = serde_json::to_vec(&ClientMsg::SendFrame {
        frame: frame.clone(),
    })
    .unwrap();
    assert!(
        sent.len() <= proto::frame::MAX_FRAME_BYTES,
        "the worst admitted request is {} bytes, over the {}-byte frame",
        sent.len(),
        proto::frame::MAX_FRAME_BYTES
    );
    let effects = send(&mut s, &mut hub, frame);
    assert_eq!(only_forwarded(&effects).kind, "forget_many");
}

#[test]
fn native_cancel_and_bulk_forget_require_a_spendable_nonce() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    for (kind, payload) in [
        (
            "cancel_native",
            serde_json::json!({"action":"cancel_native","model_id":"native-0123456789abcdef",
                "native_generation":4,"nonce":"","issued_at":proto::frame::now_ms()}),
        ),
        (
            "forget_many",
            serde_json::json!({"action":"forget_many","model_ids":["m1","m2"],
                "nonce":"","issued_at":proto::frame::now_ms()}),
        ),
    ] {
        let effects = send(&mut s, &mut hub, signed_frame(&keys, kind, payload));
        let (_, command, reason, _) = only_refusal(&effects);
        assert_eq!(command.as_wire(), kind);
        assert_eq!(reason, RefusalReason::Malformed);
    }
}

// Route deploy commands to the updater over `card.sock`. The `deploy_response` frame signs
// action `deploy`, as specified by `CommandKind::DeployResponse`. Comparing action and
// frame words directly would reject valid approvals.

fn deploy_payload(
    request_id: &str,
    bundle_sha256: &str,
    serial: u64,
    nonce: &str,
) -> serde_json::Value {
    serde_json::json!({
        "action": "deploy",
        "request_id": request_id,
        "bundle_sha256": bundle_sha256,
        "serial": serial,
        "deploy_sig": "c2lnbmF0dXJlLWJ5dGVzLXBsYWNlaG9sZGVyLTY0Ynl0ZXMtbG9uZy1wYWRkZWQtb3V0IQ==",
        "nonce": nonce,
        // Include a current timestamp so the deploy command reaches dispatch instead of
        // producing a stale refusal.
        "issued_at": proto::frame::now_ms(),
    })
}

/// Forward the whole verified deploy payload as one `ToUpdater(Response)` with the session
/// device id. Sending it through control-plane `Inbound` would target the wrong daemon.
/// Removing deploy-specific dispatch was measured to fail this effect match.
#[test]
fn a_well_formed_deploy_response_reaches_the_updater_addressed_to_the_device() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let payload = deploy_payload("req1", &"a".repeat(64), 3, "n1");
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "deploy_response", payload.clone()),
    );
    match &effects[..] {
        [Effect::ToUpdater(TunToUpdater::Response {
            device_id,
            payload: got,
        })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(
                got, &payload,
                "the whole verified payload travels, not a narrowing of it"
            );
        }
        other => {
            panic!("a well-formed deploy_response was not forwarded to the updater: {other:?}")
        }
    }
}

/// The session preserves deploy enrolment’s public key and nonce for the updater’s
/// correlated fingerprint response. Replacing the key with an empty literal was
/// measured to fail the key assertion.
#[test]
fn a_well_formed_deploy_enroll_reaches_the_updater_with_its_key_and_nonce() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "deploy_enroll",
            serde_json::json!({"action":"deploy_enroll","deploy_pub":"deploy-pub-key-bytes",
                               "nonce":"n2","issued_at": proto::frame::now_ms()}),
        ),
    );
    match &effects[..] {
        [Effect::ToUpdater(TunToUpdater::Enroll {
            device_id,
            deploy_pub,
            nonce,
        })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(deploy_pub, "deploy-pub-key-bytes");
            assert_eq!(nonce, "n2");
        }
        other => panic!("a well-formed deploy_enroll was not forwarded to the updater: {other:?}"),
    }
}

#[test]
fn every_well_formed_deploy_command_reaches_the_updater_not_the_control_plane() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    for (kind, payload) in [
        (
            "deploy_response",
            deploy_payload("req2", &"b".repeat(64), 1, "n3"),
        ),
        (
            "deploy_enroll",
            serde_json::json!({"action":"deploy_enroll","deploy_pub":"k","nonce":"n4",
                               "issued_at": proto::frame::now_ms()}),
        ),
    ] {
        let effects = send(&mut s, &mut hub, signed_frame(&keys, kind, payload.clone()));
        assert!(
            matches!(&effects[..], [Effect::ToUpdater(_)]),
            "{payload} did not reach the updater: {effects:?}"
        );
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::ToCp(_))),
            "{payload} also reached the control plane: {effects:?}"
        );
    }
}

/// A forged outer signature must produce only a client error, with neither updater dispatch
/// nor an attributed trace refusal: the signature does not establish this device authored
/// the payload. Bypassing `verify_body` for deploy commands was measured to forward the
/// forged frame and fail this test.
#[test]
fn a_forged_deploy_response_signature_produces_no_effect_to_updater() {
    let keys = Keys::generate();
    let attacker = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let body = signed_body(&attacker, &deploy_payload("req3", &"c".repeat(64), 1, "n5"));
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("deploy_response", body),
        },
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::ToUpdater(_)) || matches!(e, Effect::ToCp(_))),
        "a forged signature still reached the updater or the control plane: {effects:?}"
    );
    match &effects[..] {
        [Effect::ToClient(ServerMsg::Error { message })] => {
            assert_eq!(message, "invalid signature on deploy_response frame");
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// The session rejects an absent signature before payload parsing or updater dispatch,
/// as for other signed commands.
#[test]
fn a_deploy_enroll_with_no_signature_at_all_produces_no_effect_to_updater() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        frame(
            "deploy_enroll",
            serde_json::json!({"action":"deploy_enroll","deploy_pub":"k","nonce":"n6"}),
        ),
    );
    assert!(!effects.iter().any(|e| matches!(e, Effect::ToUpdater(_))));
    match &effects[..] {
        [Effect::ToClient(ServerMsg::Error { message })] => {
            assert_eq!(message, "invalid signature on deploy_enroll frame");
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// The session rejects cross-kind deploy payloads through `kind.accepts(&action)`.
/// Removing that guard was measured to route a `deploy_enroll` action as
/// `ToUpdater(Response)` under a `deploy_response` frame, failing `only_refusal`.
/// Comparing action words directly with frame-kind words still rejects all mismatches
/// here, but incorrectly rejects valid `deploy` under `deploy_response`. The
/// valid-response test detects that separate mutation.
#[test]
fn a_deploy_payload_cannot_be_re_kinded_across_the_two_deploy_frame_kinds() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());

    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "deploy_response",
            serde_json::json!({"action":"deploy_enroll","deploy_pub":"k","nonce":"n7"}),
        ),
    );
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::DeployResponse);
    assert_eq!(reason, RefusalReason::UnknownAction);

    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "deploy_enroll",
            deploy_payload("req4", &"d".repeat(64), 1, "n8"),
        ),
    );
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::DeployEnroll);
    assert_eq!(reason, RefusalReason::UnknownAction);

    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "deploy_response",
            serde_json::json!({"action":"stop","model_id":"m1","nonce":"n9"}),
        ),
    );
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::DeployResponse);
    assert_eq!(reason, RefusalReason::UnknownAction);
}

/// Classify malformed deploy payloads by their precise refusal reasons and prevent every
/// updater effect, independently of control-plane command tests.
#[test]
fn each_kind_of_malformed_deploy_payload_is_reported_under_its_own_reason() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    for (payload, kind, command, reason, why) in [
        (
            serde_json::json!({"action":"deploy","request_id":"r","bundle_sha256":"h","nonce":"n1"}),
            "deploy_response",
            RefusedCommand::DeployResponse,
            RefusalReason::MissingField,
            "a deploy with no serial or deploy_sig",
        ),
        (
            serde_json::json!({
                "action":"deploy","request_id":"r","bundle_sha256":"h",
                "serial":"3","deploy_sig":"sig","nonce":"n1"
            }),
            "deploy_response",
            RefusedCommand::DeployResponse,
            RefusalReason::WrongType,
            "a serial sent as a string",
        ),
        (
            serde_json::json!({
                "action":"deploy","request_id":"r","bundle_sha256":"h","serial":3,
                "deploy_sig":"sig","nonce":"n1","commit_now":true
            }),
            "deploy_response",
            RefusedCommand::DeployResponse,
            RefusalReason::UnknownField,
            "a field the signer wrote and this server would have ignored",
        ),
        (
            serde_json::json!({"action":"deploy_enroll","nonce":"n1"}),
            "deploy_enroll",
            RefusedCommand::DeployEnroll,
            RefusalReason::MissingField,
            "a deploy_enroll with no deploy_pub",
        ),
        (
            serde_json::json!({"action":"deploy_enroll","deploy_pub":7,"nonce":"n1"}),
            "deploy_enroll",
            RefusedCommand::DeployEnroll,
            RefusalReason::WrongType,
            "a deploy_pub sent as a number",
        ),
        (
            serde_json::json!("deploy_enroll"),
            "deploy_enroll",
            RefusedCommand::DeployEnroll,
            RefusalReason::Malformed,
            "signed bytes that are not an object",
        ),
    ] {
        let effects = send(&mut s, &mut hub, signed_frame(&keys, kind, payload));
        let (_, got_command, got_reason, _) = only_refusal(&effects);
        assert_eq!(got_command, command, "{why}");
        assert_eq!(got_reason, reason, "{why}");
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::ToUpdater(_))),
            "a malformed {why} still reached the updater"
        );
    }
}

/// Updater effects take device identity from the session. Signed `Deploy` and
/// `DeployEnroll` payloads reject an extra `device_id` through `deny_unknown_fields` before
/// creating an updater effect.
#[test]
fn a_deploy_kind_cannot_have_its_device_id_forwarded_from_the_payload() {
    let keys = Keys::generate();
    let victim = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());

    let mut with_device_id = deploy_payload("req5", &"e".repeat(64), 1, "n10");
    with_device_id["device_id"] = serde_json::json!(victim.device_id());
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "deploy_response", with_device_id),
    );
    let (device_id, reason, ..) = {
        let (device_id, command, reason, model_id) = only_refusal(&effects);
        (device_id, reason, command, model_id)
    };
    assert_eq!(reason, RefusalReason::UnknownField);
    assert_ne!(device_id, victim.device_id());
    assert_eq!(device_id, keys.device_id());
    assert!(!effects.iter().any(|e| matches!(e, Effect::ToUpdater(_))));

    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "deploy_response",
            deploy_payload("req6", &"f".repeat(64), 1, "n11"),
        ),
    );
    match &effects[..] {
        [Effect::ToUpdater(TunToUpdater::Response { device_id, .. })] => {
            assert_eq!(device_id, &keys.device_id());
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// Answer forged signatures without recording an attributed refusal. The signature does not
/// establish the enrolled device authored the command.
#[test]
fn a_forged_signature_is_answered_but_not_recorded_as_a_refusal() {
    let keys = Keys::generate();
    let attacker = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let body = signed_body(
        &attacker,
        &serde_json::json!({"action":"stop","model_id":"m1","nonce":"n1"}),
    );
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("stop", body),
        },
    );
    match &effects[..] {
        [Effect::ToClient(ServerMsg::Error { message })] => {
            assert_eq!(message, "invalid signature on stop frame");
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// The session rejects a missing signature before parsing, without recording an
/// attributed command refusal.
#[test]
fn a_signed_kind_with_no_signature_at_all_is_answered_and_not_recorded() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        frame("stop", serde_json::json!({"action":"stop","model_id":"m1"})),
    );
    match &effects[..] {
        [Effect::ToClient(ServerMsg::Error { message })] => {
            assert_eq!(message, "invalid signature on stop frame");
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// The session rejects non-boolean `notify.on` rather than defaulting failed
/// `as_bool()` conversion to false. That default could silently disable alerts. Because
/// the app draws its switch only from `notify_state`, the visible symptom would be a
/// switch that does not change without explaining why.
#[test]
fn a_notify_whose_on_is_not_a_boolean_is_refused_and_never_read_as_off() {
    for bad in [
        serde_json::json!("true"),
        serde_json::json!(1),
        serde_json::json!(null),
    ] {
        let keys = Keys::generate();
        let mut hub = Hub::new(16);
        let mut s = SessionState::new(device(&keys), nonces());
        // Opt in first to distinguish refusal from an unintended change to false.
        s.handle(
            &mut hub,
            ClientMsg::SendFrame {
                frame: frame("notify", serde_json::json!({"model_id":"m1","on":true})),
            },
        );
        let effects = s.handle(
            &mut hub,
            ClientMsg::SendFrame {
                frame: frame("notify", serde_json::json!({"model_id":"m1","on":bad})),
            },
        );
        let refusals: Vec<_> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::ToCp(TunToCp::Refused {
                    device_id,
                    command,
                    reason,
                    model_id,
                    ..
                }) => Some((device_id.clone(), *command, *reason, model_id.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            refusals.len(),
            1,
            "an `on` of {bad} left no refusal to record: {effects:?}"
        );
        let (device_id, command, reason, model_id) = &refusals[0];
        assert_eq!(
            device_id,
            &keys.device_id(),
            "the device came from the frame"
        );
        assert_eq!(*command, RefusedCommand::Notify);
        assert_eq!(*reason, RefusalReason::WrongType);
        assert_eq!(model_id.as_deref(), Some("m1"));

        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::SetNotify { .. })),
            "an `on` of {bad} still reached the registry: {effects:?}"
        );
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::ToClient(ServerMsg::Error { .. }))),
            "an `on` of {bad} was refused in silence: {effects:?}"
        );
    }
}

#[test]
fn a_notify_with_no_on_at_all_is_refused_rather_than_read_as_off() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame("notify", serde_json::json!({"model_id":"m1"})),
        },
    );
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::ToCp(TunToCp::Refused {
                reason: RefusalReason::MissingField,
                ..
            })
        )),
        "a notify with no `on` was not refused: {effects:?}"
    );
    assert!(!effects
        .iter()
        .any(|e| matches!(e, Effect::SetNotify { .. })));
}

/// Tolerate extra unsigned notification fields to permit additive protocol changes. Signed
/// payloads reject unknown fields because ignoring signed content could change the
/// authorized meaning. Avoiding an unnecessary version bump also avoids requiring an
/// installed app restart.
#[test]
fn a_notify_carrying_a_field_this_server_does_not_know_still_works() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::SendFrame {
            frame: frame(
                "notify",
                serde_json::json!({"model_id":"m1","on":true,"sound":"chime"}),
            ),
        },
    );
    match &effects[..] {
        [Effect::SetNotify { on, .. }] => assert!(*on),
        other => panic!("an unknown field was treated as a fault: {other:?}"),
    }
}

/// Compare the entire `NotifyState` body so undeclared extra fields cannot pass per-field
/// assertions. Preserve order when converting `BTreeSet` to `Vec`: equivalent answers with
/// unstable order can trigger redraws while the operator uses the controls.
#[test]
fn the_opt_in_echo_is_the_body_its_type_declares() {
    let models: BTreeSet<String> = ["m2", "m1", "m10"].iter().map(|s| s.to_string()).collect();
    let frame = notify_state_frame(&models);

    assert_eq!(frame.kind, NOTIFY_STATE);
    assert_eq!(
        frame.body.as_ref().expect("an echo carries a body"),
        &serde_json::json!({"models": ["m1", "m10", "m2"]}),
        "the bytes the phone reads, whole"
    );

    // Require the parsed type to serialize back to the identical body, preserving the wire
    // contract.
    let state = NotifyState::from_frame(&frame).expect("the echo is a NotifyState");
    assert_eq!(state.models, ["m1", "m10", "m2"]);
    assert_eq!(state.to_body(), *frame.body.as_ref().unwrap());
}

/// Emit an explicit empty `models` array. The app currently defaults missing data to empty,
/// which could hide an incorrectly omitted protocol field.
#[test]
fn a_device_opted_into_nothing_is_told_so_explicitly() {
    let frame = notify_state_frame(&BTreeSet::new());
    assert_eq!(
        frame.body.as_ref().expect("an echo carries a body"),
        &serde_json::json!({"models": []})
    );
}

#[test]
fn a_compact_with_a_bad_signature_is_rejected_and_not_forwarded() {
    // Compaction discards conversation context, so require the enrolled signing key before
    // forwarding.
    let keys = Keys::generate();
    let other = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let frame = signed_frame(
        &other,
        "compact",
        serde_json::json!({"action":"compact","model_id":"m1","nonce":"n1"}),
    );
    let effects = send(&mut s, &mut hub, frame);
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::ToCp(TunToCp::Inbound { .. }))),
        "a compact signed by another key was forwarded: {effects:?}"
    );
}

#[test]
fn a_payload_signed_as_a_stop_cannot_be_delivered_as_a_compact() {
    // Exercise re-kinding at the boundary. Checking only the command table’s action word
    // cannot establish enforcement in the handler.
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let frame = signed_frame(
        &keys,
        "compact",
        serde_json::json!({"action":"stop","model_id":"m1","mode":"stop","nonce":"n1"}),
    );
    let effects = send(&mut s, &mut hub, frame);
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::Compact);
    assert_eq!(reason, RefusalReason::UnknownAction);
}

#[test]
fn a_compact_naming_no_target_is_refused_rather_than_forwarded() {
    // Require the target inside the signed compact payload. Do not forward a malformed
    // request or supply an unsigned default target.
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let frame = signed_frame(
        &keys,
        "compact",
        serde_json::json!({"action":"compact","nonce":"n1"}),
    );
    let effects = send(&mut s, &mut hub, frame);
    let (_, command, _, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::Compact);
}

// The signed `revoke_device` removes an enrolment and its tunnel peer, while unsigned
// `list_devices` only reads enrolments. Revocation uses the session requester’s signature
// and a different target id inside the signed payload. Requiring matching ids would reject
// valid revokes. Taking the target from the unsigned envelope would permit retargeting.

#[test]
fn an_unsigned_revoke_device_is_refused_at_the_boundary() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        frame(
            "revoke_device",
            serde_json::json!({"device_id": "somebody-else", "nonce": "n1"}),
        ),
    );
    match &effects[..] {
        [Effect::ToClient(ServerMsg::Error { message })] => assert_eq!(
            message, "invalid signature on revoke_device frame",
            "an unsigned revoke must be refused for its signature, not as an unknown kind"
        ),
        other => panic!("expected one signature refusal, got {other:?}"),
    }
}

#[test]
fn a_list_devices_is_answered_rather_than_refused_as_an_unknown_kind() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        frame("list_devices", serde_json::json!({})),
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::ToClient(ServerMsg::Error { .. }))),
        "a list_devices must not come back as an unknown kind: {effects:?}"
    );
}

/// The test uses distinct requester and target key pairs to establish session-based
/// requester attribution and a signed target. Setting the target to
/// `self.device.device_id` was measured to fail the target assertion.
#[test]
fn a_signed_revoke_names_the_requester_from_the_session_and_the_target_from_inside_it() {
    let requester = Keys::generate();
    let victim = Keys::generate();
    assert_ne!(requester.device_id(), victim.device_id());
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&requester), nonces());
    let payload = serde_json::json!({
        "action": "revoke_device",
        "device_id": victim.device_id(),
        "nonce": "n-revoke",
        "issued_at": proto::frame::now_ms(),
    });
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(&requester, "revoke_device", payload.clone()),
    );
    match &effects[..] {
        [Effect::Revoke {
            requester: asked_by,
            target,
            nonce,
            payload: signed,
            sig,
        }] => {
            assert_eq!(asked_by, &requester.device_id());
            assert_eq!(target, &victim.device_id());
            assert_eq!(nonce, "n-revoke");
            // Preserve signed bytes verbatim. The root helper verifies against its own
            // registry, and reserializing an equivalent JSON value can change signature
            // bytes.
            assert_eq!(
                signed,
                &payload.to_string(),
                "the signed bytes must travel exactly as they were signed"
            );
            assert!(!sig.is_empty(), "the signature must travel with the bytes");
        }
        other => panic!("expected one revoke effect, got {other:?}"),
    }
}

/// Revocation belongs to this daemon’s device registry and the root WireGuard helper, so it
/// must never dispatch to the resident control plane.
#[test]
fn a_signed_revoke_is_not_forwarded_to_the_control_plane() {
    let requester = Keys::generate();
    let victim = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&requester), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &requester,
            "revoke_device",
            serde_json::json!({"action":"revoke_device","device_id":victim.device_id(),
                               "nonce":"n1","issued_at": proto::frame::now_ms()}),
        ),
    );
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::ToCp(_))),
        "a revoke reached the control plane: {effects:?}"
    );
}

#[test]
fn a_revoke_naming_no_target_is_refused_rather_than_acted_on() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "revoke_device",
            serde_json::json!({"action":"revoke_device","nonce":"n1"}),
        ),
    );
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::Revoke { .. })),
        "a targetless revoke was acted on: {effects:?}"
    );
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::RevokeDevice);
    assert_eq!(reason, RefusalReason::MissingField);
}

/// The test checks rejection of stop/revoke re-kinding in both directions to detect a
/// guard enforcing only one direction of the mismatch.
#[test]
fn a_revoke_payload_cannot_be_re_kinded_and_neither_can_a_stop_become_one() {
    let keys = Keys::generate();
    let victim = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());

    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "stop",
            serde_json::json!({"action":"revoke_device","device_id":victim.device_id(),"nonce":"n1"}),
        ),
    );
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::Stop);
    assert_eq!(reason, RefusalReason::UnknownAction);

    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "revoke_device",
            serde_json::json!({"action":"stop","model_id":"m1","nonce":"n1"}),
        ),
    );
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::Revoke { .. })),
        "a stop was delivered as a revoke: {effects:?}"
    );
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::RevokeDevice);
    assert_eq!(reason, RefusalReason::UnknownAction);
}

/// The session uses the session device as the listing recipient. Ignore a claimed body
/// id so one phone cannot direct replies into another phone’s connection.
#[test]
fn a_list_devices_is_addressed_to_the_asking_device_and_never_to_one_it_names() {
    let asker = Keys::generate();
    let other = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&asker), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        frame(
            "list_devices",
            serde_json::json!({ "device_id": other.device_id() }),
        ),
    );
    match &effects[..] {
        [Effect::ListDevices { device_id }] => assert_eq!(device_id, &asker.device_id()),
        other => panic!("expected one listing effect, got {other:?}"),
    }
}

/// Usage checks start harness processes under operator credentials. Require an enrolled
/// signature, freshness and single-use nonce before forwarding to the control plane that
/// starts them.
#[test]
fn usage_limits_is_signed_fresh_and_single_use_and_forwarded_only_then() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let at = |ms: u64| serde_json::json!({"action":"usage_limits","nonce":"u-1","issued_at":ms});

    let bare = send(
        &mut s,
        &mut hub,
        frame("usage_limits", at(proto::frame::now_ms())),
    );
    assert!(
        matches!(&bare[..], [Effect::ToClient(ServerMsg::Error { .. })]),
        "an unsigned usage_limits was not refused: {bare:?}"
    );
    let forged = send(
        &mut s,
        &mut hub,
        signed_frame(
            &Keys::generate(),
            "usage_limits",
            at(proto::frame::now_ms()),
        ),
    );
    assert!(
        matches!(&forged[..], [Effect::ToClient(ServerMsg::Error { .. })]),
        "a usage_limits signed by a key that is not enrolled was not refused: {forged:?}"
    );

    let stale = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "usage_limits",
            at(proto::frame::now_ms() - 6 * 60 * 1000),
        ),
    );
    let (_, command, reason, model_id) = only_refusal(&stale);
    assert_eq!(command, RefusedCommand::UsageLimits);
    assert_eq!(reason, RefusalReason::Stale);
    assert_eq!(
        model_id,
        Some("m1"),
        "the envelope's session, checked for shape only"
    );

    let fresh = signed_frame(&keys, "usage_limits", at(proto::frame::now_ms()));
    let first = send(&mut s, &mut hub, fresh.clone());
    assert_eq!(only_forwarded(&first).kind, "usage_limits");
    let replay = send(&mut s, &mut hub, fresh);
    let (_, command, reason, _) = only_refusal(&replay);
    assert_eq!(command, RefusedCommand::UsageLimits);
    assert_eq!(reason, RefusalReason::Replayed);
}

/// The session requires a nonempty usage-check nonce for replay protection. An empty
/// value cannot identify a spent command and must fail parsing as malformed.
#[test]
fn usage_limits_with_an_empty_nonce_is_refused() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "usage_limits",
            serde_json::json!({"action":"usage_limits","nonce":"","issued_at":proto::frame::now_ms()}),
        ),
    );
    let (_, command, _, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::UsageLimits);
}

/// The signed usage-check action must match its frame kind, independently in both
/// stop-to-usage and usage-to-stop directions.
#[test]
fn usage_limits_payloads_cannot_be_re_kinded_either_way() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let now = proto::frame::now_ms();
    for (kind, payload, refused_as) in [
        (
            "stop",
            serde_json::json!({"action":"usage_limits","nonce":"re-1","issued_at":now}),
            RefusedCommand::Stop,
        ),
        (
            "usage_limits",
            serde_json::json!({"action":"stop","model_id":"m1","nonce":"re-2","issued_at":now}),
            RefusedCommand::UsageLimits,
        ),
    ] {
        let effects = send(&mut s, &mut hub, signed_frame(&keys, kind, payload));
        let (_, command, reason, _) = only_refusal(&effects);
        assert_eq!(command, refused_as, "{kind}");
        assert_eq!(reason, RefusalReason::UnknownAction, "{kind}");
    }
}

const FOUND_ID: &str = "found/isatools/4242-987654321";

fn found_transcript_with_nonce(nonce: &str) -> Frame {
    Frame {
        model_id: None,
        ..frame(
            "found_transcript",
            serde_json::json!({ "model_id": FOUND_ID, "nonce": nonce }),
        )
    }
}

// Found Claude Code conversations are read-only and create no control authority.
// Admit `found_transcript` on the Noise session and forward the session’s device id
// even when the body claims another.
#[test]
fn a_found_transcript_request_is_forwarded_unsigned_with_the_sessions_device_id() {
    let keys = Keys::generate();
    let victim = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        frame(
            "found_transcript",
            serde_json::json!({
                "model_id": FOUND_ID,
                "before": 4096,
                "nonce": "f1",
                "device_id": victim.device_id(),
            }),
        ),
    );
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { device_id, frame })] => {
            assert_eq!(device_id, &keys.device_id());
            assert_eq!(frame.kind, "found_transcript");
            assert_eq!(frame.body.as_ref().unwrap()["model_id"], FOUND_ID);
            assert_eq!(frame.body.as_ref().unwrap()["before"], 4096);
        }
        other => panic!("unexpected {other:?}"),
    }
}

// Use signed `launch_models` for model discovery. The retired `ollama_models` kind must
// remain unknown and never reach the control plane.
#[test]
fn the_retired_ollama_models_request_is_an_unknown_kind() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        frame("ollama_models", serde_json::json!({ "nonce": "o1" })),
    );
    match &effects[..] {
        [Effect::ToClient(ServerMsg::Error { message })] => {
            assert!(message.contains("ollama_models"), "{message}")
        }
        other => panic!("expected the unknown-kind refusal, got {other:?}"),
    }
}

// Refuse `found_transcript` nonces above the byte bound and preserve one at the bound.
#[test]
fn a_found_transcript_nonce_too_wide_is_refused_at_the_boundary() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    for len in [MEASURED_NONCE_BOUND + 1, 40 * 1024] {
        let effects = send(
            &mut s,
            &mut hub,
            found_transcript_with_nonce(&"n".repeat(len)),
        );
        match &effects[..] {
            [Effect::ToClient(ServerMsg::Error { message })] => assert!(
                message.contains("found_transcript")
                    && message.contains(&MEASURED_NONCE_BOUND.to_string()),
                "{message}"
            ),
            other => panic!("a {len}-byte nonce was answered with {other:?}"),
        }
    }
    let at_bound = "n".repeat(MEASURED_NONCE_BOUND);
    let effects = send(&mut s, &mut hub, found_transcript_with_nonce(&at_bound));
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { frame, .. })] => {
            assert_eq!(frame.body.as_ref().unwrap()["nonce"], at_bound.as_str())
        }
        other => panic!("a nonce at the bound was answered with {other:?}"),
    }
}

// Found ids containing `/` are forwarded by unsigned `found_transcript` but rejected
// by `valid_model_id`. That validation governs refusal placement and notify admission here,
// not signed target interpretation. The control plane refuses signed found-id controls,
// covered by `a_signed_command_naming_a_found_id_controls_nothing` in
// `tests/found_processes.rs`.
#[test]
fn a_found_id_with_a_slash_is_forwarded_on_the_unsigned_arm_and_fails_valid_model_id() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());

    let effects = send(&mut s, &mut hub, found_transcript_with_nonce("f1"));
    assert!(
        matches!(&effects[..], [Effect::ToCp(TunToCp::Inbound { .. })]),
        "{effects:?}"
    );

    assert!(!tunneld::registry::valid_model_id(FOUND_ID));

    // An unsigned envelope naming a found id supplies no valid resident session for refusal
    // placement.
    let stale = Frame {
        model_id: Some(FOUND_ID.into()),
        ..signed_frame(
            &keys,
            "stop",
            serde_json::json!({
                "action": "stop", "model_id": FOUND_ID, "nonce": "s1", "issued_at": 0,
            }),
        )
    };
    let effects = send(&mut s, &mut hub, stale);
    let (_, command, _, on_session) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::Stop);
    assert_eq!(on_session, None);

    let effects = send(
        &mut s,
        &mut hub,
        frame(
            "notify",
            serde_json::json!({ "model_id": FOUND_ID, "on": true }),
        ),
    );
    assert!(
        matches!(&effects[..], [Effect::ToClient(ServerMsg::Error { .. })]),
        "{effects:?}"
    );
}

// An unsigned `deploy_commit` confirms the candidate build for the authenticated session
// device. Ignore any device id claimed in the body.

fn commit_frame(body: serde_json::Value) -> Frame {
    Frame {
        channel: "update".into(),
        model_id: None,
        ..frame(proto::update::DEPLOY_COMMIT, body)
    }
}

/// Mutation: build the `Commit` from `body["device_id"]` when present — the
/// `assert_eq!(device_id, &keys.device_id())` below fails against the
/// victim's id. Mutation: make `deploy_commit` a signed kind in `proto::command` — the match
/// below sees a refusal instead of a `ToUpdater`.
#[test]
fn an_unsigned_deploy_commit_reaches_the_updater_as_the_sessions_device() {
    let keys = Keys::generate();
    let victim = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        commit_frame(serde_json::json!({
            "request_id": "req-9",
            "device_id": victim.device_id(),
        })),
    );
    match &effects[..] {
        [Effect::ToUpdater(TunToUpdater::Commit {
            device_id,
            request_id,
        })] => {
            assert_eq!(
                device_id,
                &keys.device_id(),
                "the commit spoke for a device the body named, not the session's"
            );
            assert_eq!(request_id, "req-9");
        }
        other => panic!("an unsigned deploy_commit was not forwarded to the updater: {other:?}"),
    }
}

/// Mutation: default a missing `request_id` to `""` and forward anyway — the
/// `ToUpdater` this test forbids appears.
#[test]
fn a_deploy_commit_naming_no_request_goes_nowhere() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    for body in [
        serde_json::json!({}),
        serde_json::json!({"request_id": ""}),
        serde_json::json!({"request_id": 7}),
    ] {
        let effects = send(&mut s, &mut hub, commit_frame(body.clone()));
        assert!(
            matches!(&effects[..], [Effect::ToClient(ServerMsg::Error { .. })]),
            "{body} was not answered with exactly one error: {effects:?}"
        );
    }
}

#[test]
fn a_rename_targets_the_sessions_device_and_ignores_a_device_id_in_the_body() {
    let asker = Keys::generate();
    let other = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&asker), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        frame(
            "rename_device",
            serde_json::json!({ "name": "iPad", "device_id": other.device_id() }),
        ),
    );
    match &effects[..] {
        [Effect::Rename { device_id, name }] => {
            assert_eq!(device_id, &asker.device_id());
            assert_eq!(name, "iPad");
        }
        other => panic!("expected one rename effect, got {other:?}"),
    }
}

#[test]
fn a_rename_without_a_name_is_refused_as_malformed() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        frame("rename_device", serde_json::json!({})),
    );
    assert!(
        matches!(&effects[..], [Effect::ToClient(ServerMsg::Error { .. })]),
        "a nameless rename was not refused: {effects:?}"
    );
}

#[test]
fn an_unhandled_kind_still_falls_through_to_the_unknown_kind_answer() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        frame("rename_everything", serde_json::json!({ "name": "x" })),
    );
    match &effects[..] {
        [Effect::ToClient(ServerMsg::Error { message })] => {
            assert!(message.contains("rename_everything"), "{message}")
        }
        other => panic!("expected the unknown-kind refusal, got {other:?}"),
    }
}

// Route signed `root_response` to the updater over `card.sock`. This boundary verifies the
// outer signature, freshness, nonce and payload shape. The updater verifies the inner root
// signature.

fn root_payload(decision: &str, nonce: &str) -> serde_json::Value {
    let mut payload = serde_json::json!({
        "action": "root_response",
        "request_id": "root-req-1",
        "decision": decision,
        "nonce": nonce,
        "issued_at": proto::frame::now_ms(),
    });
    if decision == "approve" {
        payload["root_sig"] = serde_json::json!("aW5uZXItc2ln");
    }
    payload
}

/// Mutation: delete the `SignedAction::RootResponse` arm in `session.rs` so the
/// frame falls through to `Ok(_) => Inbound`. The match below then sees a
/// `TunToCp::Inbound`.
#[test]
fn a_signed_root_response_reaches_the_updater_unchanged() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    for decision in ["approve", "decline"] {
        let payload = root_payload(decision, &format!("n-{decision}"));
        let effects = send(
            &mut s,
            &mut hub,
            signed_frame(&keys, "root_response", payload.clone()),
        );
        match &effects[..] {
            [Effect::ToUpdater(TunToUpdater::RootResponse {
                device_id,
                payload: got,
            })] => {
                assert_eq!(device_id, &keys.device_id());
                assert_eq!(got, &payload, "the whole verified payload travels");
            }
            other => panic!("a well-formed {decision} was not forwarded: {other:?}"),
        }
    }
}

/// Mutation: remove the `root_sig` check in the `RootResponse` arm. An approve
/// with no signature is then forwarded.
#[test]
fn an_approval_with_no_root_signature_is_refused_as_malformed() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let mut missing = root_payload("approve", "n1");
    missing.as_object_mut().unwrap().remove("root_sig");
    let mut null = root_payload("approve", "n2");
    null["root_sig"] = serde_json::Value::Null;
    let mut empty = root_payload("approve", "n3");
    empty["root_sig"] = serde_json::json!("");
    for (payload, why) in [(missing, "missing"), (null, "null"), (empty, "empty")] {
        let effects = send(
            &mut s,
            &mut hub,
            signed_frame(&keys, "root_response", payload),
        );
        let (_, command, reason, _) = only_refusal(&effects);
        assert_eq!(command, RefusedCommand::RootResponse, "{why}");
        assert_eq!(reason, RefusalReason::Malformed, "{why}");
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::ToUpdater(_))),
            "an approval with a {why} root_sig reached the updater"
        );
    }
}

#[test]
fn a_root_response_is_refused_when_unsigned_re_kinded_stale_or_replayed() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());

    let effects = send(
        &mut s,
        &mut hub,
        frame("root_response", root_payload("decline", "u1")),
    );
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::ToUpdater(_))),
        "an unsigned root_response reached the updater: {effects:?}"
    );

    for (kind, payload) in [
        ("deploy_response", root_payload("decline", "k1")),
        ("stop", root_payload("decline", "k2")),
        (
            "root_response",
            deploy_payload("req1", &"a".repeat(64), 3, "k3"),
        ),
    ] {
        let effects = send(&mut s, &mut hub, signed_frame(&keys, kind, payload));
        let (_, _, reason, _) = only_refusal(&effects);
        assert_eq!(reason, RefusalReason::UnknownAction, "{kind}");
        assert!(!effects.iter().any(|e| matches!(e, Effect::ToUpdater(_))));
    }

    // This action requires `issued_at` at parse time. A missing field is `MissingField`
    // before freshness checking, unlike an explicitly stale timestamp.
    let mut old = root_payload("decline", "s1");
    old["issued_at"] =
        serde_json::json!(proto::frame::now_ms() - proto::freshness::FRESHNESS_WINDOW_MS - 1);
    let effects = send(&mut s, &mut hub, signed_frame(&keys, "root_response", old));
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::RootResponse);
    assert_eq!(reason, RefusalReason::Stale);
    let mut unstamped = root_payload("decline", "s2");
    unstamped.as_object_mut().unwrap().remove("issued_at");
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "root_response", unstamped),
    );
    let (_, _, reason, _) = only_refusal(&effects);
    assert_eq!(reason, RefusalReason::MissingField);

    let first = send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "root_response", root_payload("decline", "r1")),
    );
    assert!(matches!(&first[..], [Effect::ToUpdater(_)]), "{first:?}");
    let second = send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "root_response", root_payload("decline", "r1")),
    );
    let (_, command, reason, _) = only_refusal(&second);
    assert_eq!(command, RefusedCommand::RootResponse);
    assert_eq!(reason, RefusalReason::Replayed);
}

fn launch_models_at(nonce: &str, ms: u64) -> serde_json::Value {
    serde_json::json!({"action":"launch_models","harness":"codex","nonce":nonce,"issued_at":ms})
}

/// Establish exactly one refusal and no forwarding before reading its correlation nonce.
fn refusal_nonce(effects: &[Effect]) -> Option<&str> {
    only_refusal(effects);
    effects.iter().find_map(|e| match e {
        Effect::ToCp(TunToCp::Refused { nonce, .. }) => Some(nonce.as_deref()),
        _ => None,
    })?
}

/// Model discovery can start Codex under operator credentials, so the session requires
/// a signed command as for usage checks, then forwards it to the control plane.
#[test]
fn launch_models_signed_by_the_device_is_forwarded_to_the_control_plane() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "launch_models",
            launch_models_at("0a1b", proto::frame::now_ms()),
        ),
    );
    let forwarded = only_forwarded(&effects);
    assert_eq!(forwarded.kind, "launch_models");
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { device_id, .. })] => {
            assert_eq!(device_id, &keys.device_id())
        }
        other => panic!("expected one forwarded frame, got {other:?}"),
    }
}

/// A save changes a file the operator owns, so it must be signed, and the
/// signed part is forwarded whole for the control plane's own checks, with
/// the device taken from the session.
#[test]
fn a_write_file_signed_by_the_device_is_forwarded_and_an_unsigned_one_is_refused() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let mut part = signed_payloads::minimal("write_file");
    part["nonce"] = serde_json::json!("0c1d");
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "write_file", part.clone()),
    );
    let forwarded = only_forwarded(&effects);
    assert_eq!(forwarded.kind, "write_file");
    match &effects[..] {
        [Effect::ToCp(TunToCp::Inbound { device_id, .. })] => {
            assert_eq!(device_id, &keys.device_id())
        }
        other => panic!("expected one forwarded frame, got {other:?}"),
    }
    part["nonce"] = serde_json::json!("0c1e");
    let bare = send(
        &mut s,
        &mut hub,
        frame(
            "write_file",
            serde_json::json!({ "payload": part.to_string() }),
        ),
    );
    assert!(
        bare.iter()
            .all(|e| !matches!(e, Effect::ToCp(TunToCp::Inbound { .. }))),
        "an unsigned write_file was forwarded: {bare:?}"
    );
}

#[test]
fn an_unsigned_launch_models_is_refused() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let bare = send(
        &mut s,
        &mut hub,
        frame(
            "launch_models",
            launch_models_at("0a1b", proto::frame::now_ms()),
        ),
    );
    assert!(
        matches!(&bare[..], [Effect::ToClient(ServerMsg::Error { .. })]),
        "an unsigned launch_models was not refused: {bare:?}"
    );
    let forged = send(
        &mut s,
        &mut hub,
        signed_frame(
            &Keys::generate(),
            "launch_models",
            launch_models_at("0a1c", proto::frame::now_ms()),
        ),
    );
    assert!(
        matches!(&forged[..], [Effect::ToClient(ServerMsg::Error { .. })]),
        "a launch_models signed by a key that is not enrolled was not refused: {forged:?}"
    );
}

#[test]
fn a_stale_launch_models_is_refused_as_stale() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "launch_models",
            launch_models_at("0a1b", proto::frame::now_ms() - 6 * 60 * 1000),
        ),
    );
    let (_, command, reason, _) = only_refusal(&effects);
    assert_eq!(command, RefusedCommand::LaunchModels);
    assert_eq!(reason, RefusalReason::Stale);
}

#[test]
fn a_replayed_launch_models_is_refused_as_replayed() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let fresh = signed_frame(
        &keys,
        "launch_models",
        launch_models_at("0a1b", proto::frame::now_ms()),
    );
    let first = send(&mut s, &mut hub, fresh.clone());
    assert_eq!(only_forwarded(&first).kind, "launch_models");
    let replay = send(&mut s, &mut hub, fresh);
    let (_, command, reason, _) = only_refusal(&replay);
    assert_eq!(command, RefusedCommand::LaunchModels);
    assert_eq!(reason, RefusalReason::Replayed);
}

#[test]
fn a_payload_signed_for_launch_models_cannot_travel_as_another_kind() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let now = proto::frame::now_ms();
    for (kind, payload, refused_as) in [
        (
            "usage_limits",
            launch_models_at("0a01", now),
            RefusedCommand::UsageLimits,
        ),
        (
            "launch_models",
            serde_json::json!({"action":"usage_limits","nonce":"0a02","issued_at":now}),
            RefusedCommand::LaunchModels,
        ),
    ] {
        let effects = send(&mut s, &mut hub, signed_frame(&keys, kind, payload));
        let (_, command, reason, _) = only_refusal(&effects);
        assert_eq!(command, refused_as, "{kind}");
        assert_eq!(reason, RefusalReason::UnknownAction, "{kind}");
    }
}

/// Stale, replayed and re-kinded refusals carry the parsed command's nonce so the phone can
/// match its own request, provided it is nonempty lowercase hex within `CARRIED_NONCE_MAX`.
/// Malformed payloads have no parsed command and carry no nonce.
#[test]
fn a_stale_signed_command_is_refused_carrying_its_nonce() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let now = proto::frame::now_ms();
    let stale = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "launch_models",
            launch_models_at("0a1b2c3d4e5f6071", now - 6 * 60 * 1000),
        ),
    );
    assert_eq!(refusal_nonce(&stale), Some("0a1b2c3d4e5f6071"));

    let fresh = signed_frame(&keys, "launch_models", launch_models_at("ab12", now));
    only_forwarded(&send(&mut s, &mut hub, fresh.clone()));
    let replayed = send(&mut s, &mut hub, fresh);
    assert_eq!(refusal_nonce(&replayed), Some("ab12"));

    let re_kinded = send(
        &mut s,
        &mut hub,
        signed_frame(&keys, "usage_limits", launch_models_at("cd34", now)),
    );
    assert_eq!(refusal_nonce(&re_kinded), Some("cd34"));
}

#[test]
fn a_malformed_payload_is_refused_carrying_no_nonce() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    // An unknown signed field prevents parsing. Do not extract a correlation nonce from
    // unparsed payload bytes.
    let effects = send(
        &mut s,
        &mut hub,
        signed_frame(
            &keys,
            "launch_models",
            serde_json::json!({
                "action":"launch_models","nonce":"0a1b","issued_at":proto::frame::now_ms(),
                "surplus": true
            }),
        ),
    );
    assert_eq!(refusal_nonce(&effects), None);
}

#[test]
fn a_nonce_that_is_not_short_hex_is_not_carried() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let six_minutes_ago = proto::frame::now_ms() - 6 * 60 * 1000;
    let long = "a".repeat(65);
    for nonce in ["Not-Hex", "ABCD", long.as_str()] {
        let effects = send(
            &mut s,
            &mut hub,
            signed_frame(
                &keys,
                "launch_models",
                launch_models_at(nonce, six_minutes_ago),
            ),
        );
        assert_eq!(refusal_nonce(&effects), None, "{nonce:?} was carried");
    }
}

/// The parser rejects empty nonces at parse time as malformed, without a refusal nonce
/// or any spending. Otherwise empty values could bypass replay protection during the
/// freshness window. Retry each fixture with a nonempty nonce and require it no longer
/// fail as malformed, isolating nonce validation from other payload requirements.
/// Preview retains its optional-nonce contract.
#[test]
fn every_signed_kind_but_preview_is_refused_an_empty_nonce_at_the_boundary() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    for (kind, action) in [
        ("stop", "stop"),
        ("compact", "compact"),
        ("set_harness_model", "set_harness_model"),
        ("approval_response", "approval_response"),
        ("launch", "launch"),
        ("resume", "resume"),
        ("forget", "forget"),
        ("deploy_response", "deploy"),
        ("deploy_enroll", "deploy_enroll"),
        ("revoke_device", "revoke_device"),
    ] {
        let mut payload = signed_payloads::minimal(action);
        payload["nonce"] = serde_json::json!("");
        let effects = send(&mut s, &mut hub, signed_frame(&keys, kind, payload.clone()));
        let (_, command, reason, _) = only_refusal(&effects);
        assert_eq!(command.as_wire(), kind, "{effects:?}");
        assert_eq!(
            reason,
            RefusalReason::Malformed,
            "{kind} with an empty nonce: {effects:?}"
        );
        let nonce = effects.iter().find_map(|e| match e {
            Effect::ToCp(TunToCp::Refused { nonce, .. }) => Some(nonce.clone()),
            _ => None,
        });
        assert_eq!(nonce, Some(None), "{kind}'s refusal carried a nonce");

        payload["nonce"] = serde_json::json!(format!("n-{kind}"));
        let effects = send(&mut s, &mut hub, signed_frame(&keys, kind, payload));
        assert!(
            !effects.iter().any(|e| matches!(
                e,
                Effect::ToCp(TunToCp::Refused {
                    reason: RefusalReason::Malformed,
                    ..
                })
            )),
            "{kind} with a nonce was still refused as malformed, so the empty nonce was not what refused it: {effects:?}"
        );
    }
}

fn destination(effects: &[Effect]) -> proto::command::Route {
    use proto::command::Route;
    let [effect] = effects else {
        panic!("expected exactly one effect: {effects:?}");
    };
    match effect {
        Effect::ToCp(TunToCp::Inbound { .. }) | Effect::ToCpDroppable(TunToCp::Inbound { .. }) => {
            Route::ControlPlane
        }
        Effect::ToCp(TunToCp::OpenApp { .. }) => Route::AppOpen,
        Effect::ToCp(TunToCp::CloseApp { .. }) => Route::AppClose,
        Effect::ToUpdater(_) => Route::Updater,
        Effect::DeployDecline { .. } => Route::Updater,
        Effect::Revoke { .. } => Route::WgHelper,
        Effect::DictateBegin { .. } => Route::Dictation,
        Effect::ListDevices { .. } | Effect::Rename { .. } | Effect::SetNotify { .. } => {
            Route::Tunneld
        }
        other => panic!("not a destination, so the command was refused: {other:?}"),
    }
}

/// Compare real boundary effects with every `CommandKind` route. The table and dispatch
/// match must not disagree about the destination daemon.
#[test]
fn every_kind_goes_where_its_spec_routes_it() {
    use proto::command::{Auth, CommandKind};
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces())
        .for_connection(7, "https://10.7.0.1:8443".to_string());
    for kind in CommandKind::ALL {
        let spec = kind.spec();
        let word = kind.as_wire();
        let frame = match spec.auth {
            Auth::Signed { action, .. } => {
                let mut payload = signed_payloads::minimal(action);
                payload["nonce"] = serde_json::json!(format!("route-{word}"));
                signed_frame(&keys, word, payload)
            }
            Auth::Session => {
                let body = match kind {
                    CommandKind::Chat => serde_json::json!({ "model_id": "m1", "text": "hello" }),
                    CommandKind::CloseApp => serde_json::json!({
                        "model_id": "tunel-a1b2", "path": "site",
                        "screen": "0123456789abcdef0123456789abcdef",
                    }),
                    CommandKind::RenameDevice => serde_json::json!({ "name": "pocket" }),
                    CommandKind::Notify => serde_json::json!({ "model_id": "m1", "on": true }),
                    CommandKind::DeployCommit => serde_json::json!({ "request_id": "r1" }),
                    CommandKind::DeployDecline => {
                        serde_json::json!({ "request_id": "r1", "nonce": "n1" })
                    }
                    _ => serde_json::json!({ "nonce": format!("route-{word}"), "path": "a" }),
                };
                frame(word, body)
            }
        };
        let effects = send(&mut s, &mut hub, frame);
        assert_eq!(
            destination(&effects),
            spec.route,
            "{word} went somewhere its spec does not route it: {effects:?}"
        );
    }
}

/// The `update` log keeps every root frame since `tunneld` started. A device
/// that subscribes to the backlog is sent only the newest request's frames.
#[test]
fn root_replay_through_subscribe() {
    let keys = Keys::generate();
    let mut hub = Hub::new(64);
    for id in ["r1", "r2", "r3"] {
        for kind in [proto::update::ROOT_CARD, proto::update::ROOT_RESULT] {
            hub.ingest(Frame {
                channel: proto::update::UPDATE.into(),
                model_id: None,
                ..frame(kind, serde_json::json!({"request_id": id}))
            });
        }
    }
    let mut s = SessionState::new(device(&keys), nonces());
    let effects = s.handle(
        &mut hub,
        ClientMsg::Subscribe {
            channel: proto::update::UPDATE.into(),
            after_seq: 0,
            tail: 0,
        },
    );
    let frames: Vec<&Frame> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::ToClient(ServerMsg::Frame { frame }) => Some(frame),
            _ => None,
        })
        .collect();
    assert_eq!(
        frames.len(),
        2,
        "the newest request's card and result: {frames:?}"
    );
    for f in frames {
        assert_eq!(f.body.as_ref().unwrap()["request_id"], "r3");
    }
}
