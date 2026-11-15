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

/// A nonce log of its own for each session under test.
///
/// Fresh per call, and under a directory that lives as long as the process: a
/// log shared between tests would make one test's nonce another's replay, and
/// the tests that *are* about replay say so by opening the same path twice
/// themselves.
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

/// What the app asks for on `control`: everything after the end of the stream.
/// `Number.MAX_SAFE_INTEGER`, spelled out, because the point of these two tests
/// is what that particular request gets back.
const LIVE: u64 = 9_007_199_254_740_991;

/// The activity map is state, not an event. It is published only when it
/// changes — re-sending an identical one redraws the phone's interface under
/// whoever is using it — so a device that connects during a quiet spell is
/// never sent one at all, and shows an empty list while sessions are running.
#[test]
fn subscribing_to_control_is_told_what_is_running_now() {
    let keys = Keys::generate();
    let mut hub = Hub::new(8);
    hub.ingest(frame(
        "models",
        serde_json::json!({"models": [{"id": "m1", "state": "running"}]}),
    ));
    // Quiet, as far as the map is concerned: heartbeats keep coming and say
    // nothing about what exists.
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

/// A map that has outgrown one frame arrives as pieces sharing its sequence,
/// and every piece must reach a device subscribing afterwards. Holding only
/// whole maps sent such a device nothing, which is what a phone opened after a
/// restart showed once enough finished sub-agent rows had accumulated: "No
/// sessions yet" over six running residents.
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

/// The force-quit case: a phone closed for long enough that heartbeats alone
/// have carried the ring past its capacity — hours, at the deployed
/// `replay_cap`/`heartbeat_ms` — must still be told what is running when it
/// reopens. `subscribing_to_control_is_told_what_is_running_now` above only
/// shows the map surviving a *few* heartbeats within a ring that still holds
/// it; this shows it surviving enough to have evicted it from the ring
/// outright, which is the actual defect a resident confirmed live in the
/// directory view was not showing on the session list until an unrelated
/// launch changed the map and forced a fresh publish.
#[test]
fn subscribing_to_control_after_the_ring_has_evicted_the_map_is_still_told_what_is_running() {
    let keys = Keys::generate();
    let mut hub = Hub::new(4);
    hub.ingest(frame(
        "models",
        serde_json::json!({"models": [{"id": "m1", "state": "running"}]}),
    ));
    // Far more heartbeats than the ring's capacity, and nothing else — no
    // change to the map at all, which is the whole point: a test that
    // published a second map first would pass even without the fix, because
    // republishing is exactly what already worked.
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

/// And exactly one copy: a subscription that replays the log already carries
/// the map, and sending it again would draw the list twice.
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

/// A trace channel has no state-of-the-world frame, and must not be given one:
/// its records are the events themselves, and a repeat would be a line of the
/// transcript appearing twice.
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

/// Opening a session asks for a tail, and the answer has to come from the
/// store. The hub's ring is memory: this daemon restarts on every deploy, and a
/// channel it has not carried since answers `Replay::Complete(empty)` — no
/// records and no gap, so a conversation of a thousand records opens blank with
/// nothing on screen saying anything is missing.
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

/// And even when the ring does hold the channel: the ring keeps `replay_cap`
/// frames of whatever this daemon has carried since it started, which is a
/// suffix of the conversation and not the conversation. Two sources answering
/// the same question differently is how a phone came to show a different trace
/// depending on how recently the server had been restarted.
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

/// The converse, and the reason the rule is written on the tail rather than on
/// the channel: a subscribe with no tail is a reconnect carrying its own cursor,
/// or `control`, whose log grows by thousands of heartbeats a day. Both stay on
/// the ring, and neither may touch the store.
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
    // Stamped, as the app stamps every command it signs: a payload that says
    // nothing about when it was signed is refused as stale and forwarded
    // nowhere.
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
    // And nothing was handed onward.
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

/// An approval grants a tool the authority the harness stopped to ask about, so
/// an unsigned one must not reach the control plane at all.
///
/// The message is asserted, not merely that an error came back: a kind this
/// session refuses outright also answers with an error, and a test that took
/// any error for an answer would pass with the signature check gone.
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
    // And nothing was handed onward.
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
    // And nothing was handed onward.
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

/// A read is admitted on the Noise session and the enrolment behind it, like
/// `browse` and for the same reasons: it creates no process, writes nothing,
/// and the control plane confines it to a root this boundary does not know.
/// The boundary interprets none of the body — the path included, because
/// `browse.rs` is the single interpreter of a device-supplied path and a second
/// reader here would be a second place to get containment wrong.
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
            // Forwarded whole and unexamined: the path is the control plane's
            // to resolve, and this assertion is what would fail if this
            // boundary started editing a body it does not interpret.
            assert_eq!(frame.body.as_ref().unwrap()["path"], "src/main.rs");
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// The same property the `notify` arm rests on, and sharper here: a read
/// returns the operator's file contents, so the device the answer is addressed
/// to must be the one the Noise session authenticated. Read the id out of the
/// body instead and one enrolled phone could have another phone's session
/// answered with a file it asked for — an unsigned frame choosing its own
/// recipient, with no signature check anywhere on this path to stop it.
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

/// Nothing this boundary will not admit reaches the control plane, and `read`
/// buys no exemption from the two gates that were already there.
///
/// A sender with no enrolment never gets a `SessionState` at all — the registry
/// lookup that builds one is in `ws.rs`, ahead of this file, and is what
/// `serve.rs` covers for every kind at once. What is testable from here is the
/// rest of the admission: the version gate above the match, and the arm's own
/// word. The near-miss kind is deliberate — a `starts_with` where an equality
/// belongs would admit an unnamed kind, and this is what would notice.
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

/// What `tunel-cp`'s reader measured a window against, spelled out here rather
/// than imported from the boundary it is testing.
///
/// `read.rs` shrinks a file window until the *serialized frame* fits the
/// delivery ceiling, and it measures against placeholders as wide as every
/// field a later hand stamps — the echoed nonce among them, at
/// `MAX_STAMPED_BYTES`. Written as a literal for the reason `EVERY_COMMAND`'s
/// words are written out below: taking the number from the constant under test
/// would let the bound move and every assertion move with it, and a bound that
/// can be widened — or set to zero — with nothing going red is not a bound
/// anything has been shown to check.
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
    // The proto answer budget and this boundary use one constant; it is held
    // here to the width the reader measured with.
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

/// A window is cut to fit *before* the nonce is echoed onto it, so a nonce
/// wider than the width that cutting assumed makes an already-measured frame
/// bigger after the fact. At 40 KiB it puts a 24 KiB window past what the link
/// will carry at all: the answer is dropped somewhere below, and the phone that
/// asked holds a spinner nothing ever stops.
///
/// Both sizes, because they fail differently. The 40 KiB one is the shape that
/// motivated the bound; the one-byte-over one is what stops the bound being
/// quietly widened, and neither on its own would notice that.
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

/// The other side of the same bound, and the whole reason it is a pair: with
/// only the refusal above, the bound could be zero — or one — and nothing here
/// would say so, while every real read the phone sends was refused.
///
/// The nonce is asserted to arrive whole as well as to arrive. Trimming it to
/// the bound would satisfy "the read was forwarded" and leave the phone a
/// correlation token that matches nothing it asked for, which is worse than the
/// refusal above: the request is answered, and the answer belongs to no
/// question.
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

/// A refusal says which command and why — in a sentence to the device, because
/// the closed vocabulary has no word for either half of this one.
///
/// `RefusedCommand` has no `Read` variant, and `RefusalReason` has no reading
/// of "too long": the nearest is `WrongType`, which means a field of the wrong
/// JSON type, and a nonce of 40 KiB is the right type. Both sets are mirrored
/// by hand in the phone, so a word added on this side that the app has no
/// sentence for reaches an operator as an unreadable refusal.
///
/// So this refusal is answered and not recorded: the device is told, and
/// nothing reaches the operator's trace. That is a limit of this bound rather
/// than a property of it, and it is asserted here so that a later round adding
/// the vocabulary has a test that names what changed.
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
            // Which command, why, and the width it may not exceed. A message
            // saying only "too long" leaves whoever reads it on the phone
            // unable to tell which of the two things a device sends carrying a
            // nonce was refused.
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

/// Choosing whether a session's news reaches this phone changes nothing but
/// where this device's own alerts go, so the Noise session and enrolment are
/// the whole authentication — as they are for `chat`.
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

/// The opt-in's owner is the session's own device and never what the frame
/// claims. This is the whole of what makes `notify` safe to leave unsigned: a
/// device can change where its own alerts go and nothing else. Read the id out
/// of the body instead and an unsigned frame silences somebody else's phone,
/// with the signature check that was never there as the only thing that would
/// have stopped it.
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

/// The off switch has to be carried too, or a bell can be rung and never
/// silenced.
#[test]
fn a_notify_that_turns_it_off_says_so() {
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

/// A frame with nothing to name would otherwise be stored against the empty
/// string, and the device would be subscribed to a session that cannot exist.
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

/// Every distinct id stored is a key kept for the life of the enrolment and one
/// atomic rewrite of the whole registry, so what a device can name has to have
/// the shape a resident id really has.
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
    // And the shape a real one has is still accepted.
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

/// An activity map with these ids in it, so a `notify` can be asked about a
/// resident this server has actually heard of. Built as a body literal rather
/// than from `ModelRow`: only `id`, `state` and `last_activity` are required,
/// and the rest defaulting is what the reader is asked to tolerate anyway.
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

/// An opt-in is a key kept for the life of the enrolment, so what a device may
/// name is bounded by what exists: the activity map is the list of what exists,
/// and this boundary is where a name that is not on it stops.
///
/// The accepted half is the control. Without it this test passes just as well
/// against a boundary that refuses every `notify` the moment any map is
/// published, which is the whole feature broken and not a bound at all.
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

    // The control: a session the map does have is still settable.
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

/// The window between a launch and the first activity map that names it is
/// real, and it is exactly when the operator taps the bell on the session they
/// have just started. With no map to check against, "this resident does not
/// exist" is a claim this boundary cannot make — so it does not make it.
///
/// Silence is not evidence of absence here, the same way `Unreachable` is not
/// `Stopped` in the lifecycle.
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

/// The refusal reads the *session's* device and the frame's model, never the
/// other way round. This is the same property the accepted path rests on, and
/// the refusal path is where it is easiest to lose: a refusal addressed to a
/// device the frame named would be a record about somebody else's phone, in
/// somebody else's trace.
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

/// The bell has to be drawn from what the server holds, not from whatever the
/// app last remembered: two phones may sit on the same session with different
/// answers, and a device that has just re-enrolled or reinstalled has no
/// memory at all. Like the activity map, this is state rather than an event,
/// so it is sent to whoever subscribes to control.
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
    // Synthesised here rather than replayed from the channel, so it must not
    // claim a position in the stream and hide a real frame behind its seq.
    assert_eq!(states[0].seq, 0);
}

/// A trace channel gets no opt-in state: it is the control channel that the
/// interface draws its bells from, and a device may be on many traces.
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

/// A device that changes its mind and then resubscribes — the app does this on
/// every reconnect — must not be handed back the answer it just replaced.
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
        },
    );
    assert!(matches!(
        &effects[..],
        [Effect::ToCp(TunToCp::RangeRequest {
            from_seq: 3,
            to_seq: 7,
            ..
        })]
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
            fr.seq = 9; // every piece of a split record shares its sequence
            fr.part = Some(part);
            fr.parts = Some(3);
            s.on_live(&fr)
        })
        .collect();
    // Without every piece the phone holds a record it can never rejoin, and
    // shows nothing where the resident's largest work should be.
    assert_eq!(sent, vec![0, 1, 2]);
}

// ---------------------------------------------------------------------------
// The refusal `tunneld` reports to the control plane.
//
// `tunneld` is a system unit in a different trust domain and cannot take the
// control plane's registry file lock, so it cannot write the refusal record
// itself. It rejects at the boundary — the malformed frame never travels
// deeper — and says what it rejected, so the control plane writes the record.
// These tests pin the message's shape; the call site that raises it lives in
// `session.rs` beside the one arm that decides what a device may send.
// ---------------------------------------------------------------------------

use proto::link::{RefusalReason, RefusedCommand};

/// Every command this boundary can refuse, and every reason it can give. Both
/// arrays are matched exhaustively below, so a variant added without a wire
/// word fails to compile rather than reaching a trace as a surprise.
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

    // A refused command that named no session it could be recorded against.
    // The control plane still owes the operator the record; where it lands is
    // its decision, and `null` is how it is told there is no session to use.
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

/// The words go into a durable trace and are read back months later, so they
/// must not drift with a rename here — the same reason `MarkKind` states its
/// subtypes rather than deriving them from its variant names. Two sources for
/// one word is how they drift, so the serialized form and the accessor are
/// asserted equal for every variant rather than written down twice.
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

    // Named, so that renaming one is a change to this list and not a silent
    // change to what an operator reads in a trace six months from now.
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

/// The whole point of the closed sets: a refusal describes what was rejected
/// without carrying the rejected bytes. If `command` or `reason` were ever
/// widened to a `String`, a malformed frame's own text would ride this message
/// into the operator's trace unexamined — which is the shape a refusal record
/// exists to avoid, not to create.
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

/// `device_id` is the session's, never the frame's — the same property the
/// `notify` arm rests on. A refusal is written into a trace the operator
/// reads, so a frame that could name the device would let one enrolled phone
/// author a record attributed to another.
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

// ---------------------------------------------------------------------------
// The typed parse at the boundary.
//
// The eight signed kinds are read here with the same type the control plane
// reads them with, from the bytes the signature covers. A payload that will
// not read is refused and travels no further; what travels instead is the
// description of the refusal, so the control plane can write it into the
// operator's trace.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Freshness, and single use.
//
// A signature proves who wrote a command and that nothing changed it. It says
// nothing about *when*, so a payload captured once would otherwise be a command
// that keeps working for as long as the key stays enrolled — a stop, a forget,
// a launch into a directory the operator once chose. Two checks close that and
// they answer different questions: how long a captured payload is worth
// anything at all, and whether this exact one has already been carried out.
//
// The `warn!` an unstamped command raises is not asserted here — this file
// installs no tracing subscriber, and adding one for a single line would be a
// second mechanism to keep working. The walkthrough is where that line is read,
// off the real server log an app that does not yet stamp the field produces.
// ---------------------------------------------------------------------------

/// A signed stop naming `m1`, with whatever `issued_at` and nonce are given.
fn stop_payload(nonce: &str, issued_at: u64) -> serde_json::Value {
    serde_json::json!({
        "action": "stop",
        "model_id": "m1",
        "nonce": nonce,
        "issued_at": issued_at,
    })
}

/// The one command a run handed onward, having established it was not also
/// refused. The mirror of `only_refusal`: a command that is forwarded *and*
/// refused is the worst of both.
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

/// A stop from an app older than the field says nothing about when it was
/// signed, and a claim that cannot be checked is not evidence: it is refused
/// under the word a command signed too long ago already gets, rather than a
/// second word the operator has never been shown. It was carried for one
/// release so the server and the app could be deployed in either order — every
/// action struct refuses an unknown field, so an app stamping before the server
/// accepted it would have had every command refused as malformed. That release
/// has shipped.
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

/// The refusal must not spend the nonce: the same device, once it has been
/// cold-launched onto an app that stamps the field, sends its next stop with
/// whatever nonce it generates, and nothing about a refused command should have
/// consumed anything. Checked here rather than assumed from the arm order,
/// because that order is what the guard sequence in `session.rs` is for.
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

    // The identical bytes, as a capture of the first would be.
    let second = send(&mut s, &mut hub, signed_frame(&keys, "stop", payload));
    let (_, command, reason, _) = only_refusal(&second);
    assert_eq!(command, RefusedCommand::Stop);
    assert_eq!(reason, RefusalReason::Replayed);
}

/// Two devices are two namespaces. An enrolled phone must not be able to make
/// another device's next command fail by using the nonce it is about to.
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

/// The property an in-process set cannot have. Every deploy restarts this
/// daemon, so a payload captured before one would be replayable after it unless
/// the log is on disk — which is precisely the window an attacker holding a
/// captured payload has the most time to use.
///
/// The first log is **dropped** before the second is opened; a test that merely
/// built a second `NonceLog` beside the first would pass against a set that
/// never touched a file.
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

/// The nonce is spent where the command is carried out and nowhere earlier. A
/// payload delivered under a kind it was not signed for is refused by the
/// re-kinding guard, and must leave the nonce unspent — otherwise anyone able
/// to put a frame on this boundary could burn a command the operator is about
/// to send by delivering a copy of it under the wrong kind.
#[test]
fn a_command_refused_before_it_ran_leaves_its_nonce_unspent() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let payload = stop_payload("n1", proto::frame::now_ms());

    // Signed as a stop, delivered as a forget.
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

/// One signed frame from this device, kinded as `kind` and carrying `payload`
/// inside the signature.
fn signed_frame(keys: &Keys, kind: &str, payload: serde_json::Value) -> Frame {
    frame(kind, signed_body(keys, &payload))
}

fn send(s: &mut SessionState, hub: &mut Hub, frame: Frame) -> Vec<Effect> {
    s.handle(hub, ClientMsg::SendFrame { frame })
}

/// The refusal a run reported, having first established that the refused frame
/// was not also forwarded. A refusal that still forwards is worse than no
/// refusal at all: the malformed command runs *and* the trace says it was
/// stopped.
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

/// The defect the typed boundary exists for, in the state it actually occurs
/// in: a `stop` signed over bytes that name no target. The signature is this
/// device's own and good, so nothing about authentication catches it; the
/// target was then completed downstream from `frame.model_id`, a routing field
/// no signature covers, so the signed command could be pointed at any resident
/// in transit.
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
    // The envelope's routing field says where the record belongs. It is not
    // the target — nothing signed it — which is exactly why the command was
    // refused rather than completed from it.
    assert_eq!(model_id, Some("m1"));
}

/// Every class of malformation the boundary can meet, and the word each is
/// reported as. The reasons are read back out of a durable trace, so a payload
/// reported under the wrong one describes a fault that did not happen.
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

/// The signature covers `body.payload` and the action is read from inside it,
/// so a payload signed for one action must not be re-kinded into another by
/// the unsigned envelope that carries it. The control plane checks this too;
/// the boundary refusing it means the re-kinded frame never reaches a handler
/// at all.
#[test]
fn a_payload_signed_for_one_action_cannot_be_re_kinded_into_another() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    // A well-formed forget — the operator really did sign this — carried on a
    // frame that says `stop`.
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

/// The same guard as above, aimed at the newest member of the signed set.
///
/// The two ways of getting it wrong are both here, because they fail for
/// different reasons and only one of them is symmetrical. A payload signed to
/// compact a session, delivered on a frame that says `set_harness_model`, is a
/// device spending someone's signature on a standing change to the terms every
/// later turn runs under; and a payload signed to switch the model, delivered
/// on a frame that says `compact`, is that same signature spent on discarding
/// the conversation instead. Neither is what the operator authorised, and both
/// are refused before any handler sees them.
///
/// Mutation: in `session.rs`, delete the `if !kind.accepts(&action)` guard,
/// or make `SignedAction::SetHarnessModel`'s `name()` answer `"compact"`. Either
/// forwards one of these two as a command, and `only_refusal` panics on the
/// `TunToCp::Inbound` it finds.
#[test]
fn a_payload_signed_for_one_action_cannot_be_re_kinded_into_a_model_switch() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());

    // A well-formed compact, carried on a frame that says `set_harness_model`.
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

    // And the other way round: a well-formed model switch on a `compact`
    // frame.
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

/// The same property the `notify` arm rests on, now that a second thing this
/// boundary sends inward carries a device id: it comes from the session, so a
/// body naming another device cannot author a record attributed to it. Here
/// the naming is itself the fault — a surplus field in signed bytes — which is
/// the only way a signed payload can carry one at all.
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

/// The record's home is checked for shape before it travels. The envelope's
/// `model_id` is the sender's own bytes — no signature covers it — so an id
/// that could not be a resident's names no session, and the control plane
/// decides where such a refusal lands rather than being handed a channel name
/// minted by whoever sent the frame.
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

/// A refused frame is described, never carried. `Refused` has no field for the
/// frame, and this is what keeps that true at the one place it is constructed:
/// the malformed command must not travel one hop past the boundary whose whole
/// job is stopping it.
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
            // The marker is the surplus field's own *name*, because that is
            // where the sender's bytes end up: a parser's sentence for an
            // unknown field quotes the key and not the value.
            serde_json::json!({"action":"launch","nonce":"n1","hunter2":{"secret":true}}),
        ),
    );
    // Checked over every effect, and before anything else is asserted: the
    // ways the sender's bytes escape are the frame being forwarded after all
    // and a parser's own sentence being copied into a message, and both are
    // effects this would otherwise never look at.
    let produced = format!("{effects:?}");
    assert!(
        !produced.contains("hunter2"),
        "the refused payload's own bytes travelled with the refusal: {produced}"
    );
    only_refusal(&effects);
}

/// What still gets through, kind by kind, in the shape the app really sends.
/// The strict parse is a narrowing, and the thing a narrowing does wrong is
/// refuse what was always valid — which on `stop` is the kill switch.
///
/// Covers the kinds that route to `TunToCp::Inbound` — the rows below are the
/// list, so adding one here is how a new kind joins.
/// `deploy_response` and `deploy_enroll` route to `Effect::ToUpdater`
/// instead — a different destination entirely, not merely a different frame
/// kind — so they get their own sibling assertion,
/// `every_well_formed_deploy_command_reaches_the_updater_not_the_control_plane`,
/// rather than an eighth row here that would silently need a different match
/// arm underneath it.
///
/// Each row is given a nonce of its own before it is signed. The rows are the
/// shape the app sends and every one of them writes `n1`, which is fine as a
/// shape and is a replay as a sequence: a nonce is spent per device, not per
/// command word, so nine commands under one token from one phone are one
/// command and eight repeats of it.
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
        // Stamped here rather than in each literal above, beside the nonce this
        // loop already varies: every one of these is a command the app signs,
        // and one saying nothing about when it was signed is refused as stale
        // before its shape is ever read.
        payload["issued_at"] = serde_json::json!(proto::frame::now_ms());
        let effects = send(&mut s, &mut hub, signed_frame(&keys, kind, payload.clone()));
        match &effects[..] {
            [Effect::ToCp(TunToCp::Inbound { device_id, frame })] => {
                assert_ne!(kind, "open_app", "an open is its own message");
                assert_eq!(device_id, &keys.device_id());
                assert_eq!(frame.kind, kind);
            }
            // The opener is the connection, and the origin is what the
            // control plane builds the app's from.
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

/// The ceiling is the transport's, so the worst request it admits — every id
/// as long as the tunnel allows — must still be one frame the phone can send,
/// and must be handed onward. A ceiling raised past what fits fails here
/// rather than as a removal a phone sends and never hears back from.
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

// ---------------------------------------------------------------------------
// The two deploy kinds: signed like the other five, but routed to the
// updater over `card.sock` rather than to the control plane. Their re-kinding
// guard is also different in kind, not just in words: `deploy_response`'s
// frame kind and its payload's `action` word deliberately do not match (see
// `CommandKind::DeployResponse`'s row in `proto::command`), which is exactly the shape a naive
// `action.name() != frame.kind` check would refuse even when the phone did
// everything right.
// ---------------------------------------------------------------------------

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
        // Stamped as the app stamps every command it signs: an unstamped one is
        // refused as stale and reaches neither the updater nor the trace.
        "issued_at": proto::frame::now_ms(),
    })
}

/// Property: a well-formed, outer-signed `deploy_response` produces exactly
/// one `Effect::ToUpdater(TunToUpdater::Response { .. })`, addressed to the
/// *session's* device id, carrying the verified payload whole — never a
/// `TunToCp::Inbound`, which is the wrong destination for something that
/// creates no resident process and touches no trace.
///
/// Mutation: in `session.rs`, delete the `Ok(SignedAction::Deploy(_))` arm so
/// deploy frames fall through to the generic `Ok(_) => Inbound` arm. Run by
/// hand: the match below then sees `Effect::ToCp(TunToCp::Inbound { .. })`
/// instead of `Effect::ToUpdater`, and this test's `match &effects[..]`
/// panics on `other`.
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

/// Property: a well-formed, outer-signed `deploy_enroll` produces exactly one
/// `Effect::ToUpdater(TunToUpdater::Enroll { .. })`, with the device id from
/// the session and the enroll's own `deploy_pub`/`nonce` carried through so
/// the fingerprint answer can echo the nonce back.
///
/// Mutation: in `session.rs`, swap `enroll.deploy_pub` for a literal (e.g.
/// `String::new()`) in the `Enroll` construction. Run by hand: this test's
/// `assert_eq!(deploy_pub, "deploy-pub-key-bytes")` fails against the empty
/// string.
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

/// Sibling to `every_well_formed_signed_command_still_reaches_the_control_plane`:
/// both deploy kinds land as `Effect::ToUpdater`, never as `Effect::ToCp`.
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

/// A forged outer signature on a `deploy_response` is answered exactly like a
/// forged signature on any other signed kind: an `Error` to the client, no
/// `TunToCp::Refused` (the boundary has no evidence this device sent it), and
/// — the property specific to deploy — no `Effect::ToUpdater` either. The
/// missing case (`Effect::ToUpdater` on a forged signature) is exactly the
/// failure a device's own bytes would let it reach the updater without ever
/// having been signed by the enrolled identity key.
///
/// Mutation: in `session.rs`'s combined signed match arm, drop the
/// `verify_body` gate for the deploy kinds — e.g. change the arm's guard so a
/// `deploy_response`/`deploy_enroll` frame falls through to unsigned handling
/// (the `chat`/`browse`/`read` treatment), forwarding the frame regardless of
/// signature. Run by hand: this test's `assert!(!effects.iter().any(...
/// ToUpdater ...)))` fails because the forged frame now reaches the updater.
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

/// A `deploy_enroll` with no signature at all is the same case as no
/// signature on any other signed kind: there are no bytes to verify, so it
/// never reaches the parse, and — the deploy-specific property — never
/// reaches `Effect::ToUpdater`.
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

/// The re-kinding guard, specifically at the point the table's
/// `deploy_response` row (action word `deploy`) exists to handle: a well-formed `deploy_enroll` payload's action word
/// carried on the `deploy_response` frame kind (and the reverse), where a
/// check that only compared `action.name()` against `frame.kind` by exact
/// equality would wrongly accept a `deploy_enroll` payload delivered as a
/// `deploy_response`, since nothing would be there to refuse the mismatch at
/// all.
///
/// Mutation: in `session.rs`, delete the `if !kind.accepts(&action)` guard
/// entirely. Run by hand: the
/// first case in this loop — a `deploy_enroll` payload under the
/// `deploy_response` frame kind — no longer hits any refusing arm and instead
/// falls into the `CommandKind::DeployResponse` arm, producing
/// `Effect::ToUpdater(TunToUpdater::Response { .. })`; `only_refusal` then
/// panics with "nothing reported a refusal". (Making `accepts` compare the
/// action word with the frame kind's own wire word does *not*
/// break this test — every case here uses a payload whose action word
/// already differs from its frame's *own* kind, so a same-kind check still
/// refuses each one; that mutation is instead caught by
/// `a_well_formed_deploy_response_reaches_the_updater_addressed_to_the_device`,
/// whose payload's action word genuinely is `"deploy"` under frame kind
/// `"deploy_response"`.)
#[test]
fn a_deploy_payload_cannot_be_re_kinded_across_the_two_deploy_frame_kinds() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());

    // A well-formed `deploy_enroll` payload, sent under the `deploy_response`
    // frame kind.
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

    // And the reverse: a well-formed `deploy_response` payload (action
    // `"deploy"`), sent under the `deploy_enroll` frame kind.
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

    // And an action belonging to a wholly different signed kind, sent as a
    // deploy_response.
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

/// Every class of malformation the boundary can meet on the two deploy kinds,
/// mirroring `each_kind_of_malformed_signed_payload_is_reported_under_its_own_reason`
/// for the original five. Refused and reported, never forwarded to the
/// updater.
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

/// The same property the `notify`/`forget` arms rest on, now for the two
/// kinds that route to the updater rather than the control plane: the device
/// id an `Effect::ToUpdater` carries comes from the *session*, never from the
/// signed payload. Neither `Deploy` nor `DeployEnroll` declares a `device_id`
/// field at all — both `deny_unknown_fields` — so the only way a payload can
/// even attempt to claim one is as a surplus field, which is refused before
/// any `Effect::ToUpdater` is built.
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

    // And on the happy path, with no such surplus field at all: the
    // `ToUpdater` still carries the session's device id, never anything the
    // payload could have said.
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

/// A forged signature is not reported as a refusal. It is answered to the
/// client exactly as it was before and nothing is recorded — the boundary has
/// no evidence the enrolled device sent it at all, and a record naming that
/// device would be attributing to it something anyone on the link could have
/// written.
///
/// Pinned so that this stays a deliberate boundary of the refusal record
/// rather than an omission nobody noticed.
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

/// And a body with no signed bytes at all is the same case: there is nothing
/// to verify, so it never reaches the parse.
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

/// The defect this closes, in the operator's own terms: a `notify` whose `on`
/// is of the wrong type silently switched their alerts *off* and wrote that to
/// the registry. `as_bool()` answers `None` for `"true"` and for `1`, and the
/// old default read that as "off".
///
/// What made it the shape this codebase says it cannot notice is what the
/// operator would have seen: the bell renders only from the `notify_state`
/// echo and never optimistically, so the symptom was a toggle that refuses to
/// move, with nothing said anywhere.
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
        // Opt in first, so "refused" and "switched off" are distinguishable:
        // if the refusal silently fell through to `false` this device's own
        // set would lose the model, which is the defect.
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

        // Nothing was written, and nothing was quietly switched off.
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::SetNotify { .. })),
            "an `on` of {bad} still reached the registry: {effects:?}"
        );
        // And the operator is told, rather than left with a toggle that will
        // not move for a reason nothing states.
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::ToClient(ServerMsg::Error { .. }))),
            "an `on` of {bad} was refused in silence: {effects:?}"
        );
    }
}

/// Absent is the same fault as mistyped, and for the same reason: there is no
/// value to act on, so acting on one is inventing it.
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

/// Leniency is retained where a field carries no authority. Only a *signed*
/// payload rejects unknown fields, because there a field the signer wrote and
/// the server ignored changes the meaning of what was signed. Rejecting them
/// here would make every additive protocol change a version bump, and under
/// the operator's decision every bump is a dead phone until they force-close.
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

/// The opt-in echo is `proto::payload::NotifyState`, whole — not a `json!`
/// literal that happens to match the type the phone reads it with.
///
/// Asserted as the entire body rather than field by field, because the
/// question is what the wire carries and not what one field says: a literal
/// grows a key nobody declared without any field-wise assertion noticing, and
/// this frame's shape is the only statement of it either side had.
///
/// The order is the assertion. `notify_models` is a `BTreeSet` and the type's
/// field is a `Vec`, so the port is exactly where sortedness could be lost —
/// and an app comparing this against what it holds redraws under the user's
/// fingers when two identical answers arrive spelled differently.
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

    // And it reads back as the type that now builds it: a body that parsed but
    // re-emitted a different shape would rewrite the protocol the moment the
    // construction site moved onto the type.
    let state = NotifyState::from_frame(&frame).expect("the echo is a NotifyState");
    assert_eq!(state.models, ["m1", "m10", "m2"]);
    assert_eq!(state.to_body(), *frame.body.as_ref().unwrap());
}

/// A device that asked about nothing gets an empty list, not an absent field.
///
/// The distinction is the whole of the bell's state on a fresh install: the
/// app's reader defaults an absent `models` and would draw the same thing
/// either way, so an echo that dropped the key would look right for exactly as
/// long as nobody changed that default.
#[test]
fn a_device_opted_into_nothing_is_told_so_explicitly() {
    let frame = notify_state_frame(&BTreeSet::new());
    assert_eq!(
        frame.body.as_ref().expect("an echo carries a body"),
        &serde_json::json!({"models": []})
    );
}

// ---------------------------------------------------------------------------
// Compacting a resident's conversation: signed like a stop, and refused the
// same way when the signature or the payload does not hold up.

#[test]
fn a_compact_with_a_bad_signature_is_rejected_and_not_forwarded() {
    // The one property this boundary exists for. A device that cannot sign
    // cannot discard the conversation a model is working from.
    let keys = Keys::generate();
    let other = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    // Signed by a key this session was never paired with.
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
    // The re-kinding guard, exercised through the boundary rather than by
    // asserting on the table's action word — that is the kind's own word,
    // so an assertion on it answers correctly before any of this exists and
    // could never have failed.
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
    // The field that decides whose conversation is discarded is not one to
    // default, and the refusal has to happen here — the boundary whose job is
    // stopping a malformed command does not hand it one hop deeper.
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

// ---------------------------------------------------------------------------
// Taking a device's access away. Two kinds, and they sit on opposite sides of
// the signature rule: `revoke_device` removes an enrolled identity and the
// tunnel peer under it, and `list_devices` is a read of what is enrolled.
//
// The two devices in a revoke are never the same one. The signature is the
// *requester's* — the phone in the operator's hand — and the `device_id`
// inside it names the *target*. A boundary that required them to match would
// refuse every real revoke, and one that read the target from the envelope
// would let an approval signed for one device be re-aimed at another.
// ---------------------------------------------------------------------------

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

/// The property the whole revocation path rests on: the requester comes from
/// the session and the target comes from inside the signature, and they are
/// **different devices**. Two real keypairs, so an implementation that echoed
/// the session's own id as the target — or read the target off the frame
/// envelope, which no signature covers — is visible here rather than hidden
/// behind one id standing for both.
///
/// Mutation: in `session.rs`'s `RevokeDevice` arm, set `target` to
/// `self.device.device_id.clone()`. Run by hand: the `assert_eq!` on `target`
/// fails, naming the requester where the victim should be.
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
            // Verbatim, never re-serialized: the root helper checks this
            // signature against its own copy of the registry, and a
            // re-encoded copy of the same value is different bytes.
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

/// A revoke is never handed to the control plane. It acts on this daemon's own
/// registry and on a WireGuard peer only the root helper can reach, neither of
/// which `tunel-cp` has ever seen.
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

/// The field that decides *whose* access is taken away is not one to default.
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

/// A payload the operator signed to stop a resident must not become an
/// instruction to remove a device, and vice versa. Both directions, because
/// each alone passes a guard that only compares one way round.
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

/// The listing is addressed to the device that asked, from the session — the
/// same rule `notify` and `read` rest on. A body naming a device is not read,
/// so one enrolled phone cannot have a listing delivered to another.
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

/// Asking for the usage limits makes the control plane start harness
/// processes, so the boundary holds it to everything a signed command is held
/// to: a signature by the enrolled key, freshness, and a nonce spent once. Only
/// then is it forwarded — to the control plane, which is what starts them,
/// never answered here the way `list_devices` is.
#[test]
fn usage_limits_is_signed_fresh_and_single_use_and_forwarded_only_then() {
    let keys = Keys::generate();
    let mut hub = Hub::new(16);
    let mut s = SessionState::new(device(&keys), nonces());
    let at = |ms: u64| serde_json::json!({"action":"usage_limits","nonce":"u-1","issued_at":ms});

    // Unsigned: the bare payload as a body, and a signature by another key.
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

    // Stale: signed long enough ago that a captured copy no longer works.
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

    // Fresh: forwarded, once.
    let fresh = signed_frame(&keys, "usage_limits", at(proto::frame::now_ms()));
    let first = send(&mut s, &mut hub, fresh.clone());
    assert_eq!(only_forwarded(&first).kind, "usage_limits");
    let replay = send(&mut s, &mut hub, fresh);
    let (_, command, reason, _) = only_refusal(&replay);
    assert_eq!(command, RefusedCommand::UsageLimits);
    assert_eq!(reason, RefusalReason::Replayed);
}

/// An empty nonce spends nothing, so a usage_limits carrying one would be
/// replayable; it is refused as a malformed command instead.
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

/// A payload signed for `usage_limits` cannot be delivered as a stop, and a
/// stop's payload cannot be delivered as a usage check: the action inside the
/// signature has to be the kind the frame claims.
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

/// A found row's id: `found/<owner>/<pid>-<starttime>`.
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

// Operator, 2026-10-27: "(5) let’s try then." A page of a Claude Code
// conversation found running inside a resident is a read, admitted on the
// Noise session like `read`. Quantity: what reaches the control plane, and
// whose device id it carries when the body names another device.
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

// The launch list's old ask for Ollama's model names is gone: the wheel asks
// with a signed `launch_models`. The old kind now meets the unknown-kind
// answer and never reaches the control plane.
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

// Operator, 2026-10-27: "(5) let’s try then." Quantity: whether a nonce one
// byte past the bound a page is measured for reaches the control plane, and
// whether one at the bound does.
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

// Operator, 2026-10-27: "(5) let’s try then." A found id carries a `/`. The
// unsigned `found_transcript` arm forwards it; `valid_model_id` rejects it,
// which only decides the session a signed command's refusal is recorded
// against and `notify`'s answer. A signed body naming a found id is not
// checked here: the control plane refuses it, pinned by
// `a_signed_command_naming_a_found_id_controls_nothing` in tunel-cp's
// `tests/found_processes.rs`. Quantity: the arm's forwarding,
// `valid_model_id`'s verdict, the refusal's recorded session, and `notify`'s
// answer.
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

    // A signed command whose envelope names a found id is recorded against no
    // session: the id is not one a resident could have.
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

    // And `notify`, the unsigned kind that does check the id, refuses it.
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

// ---------------------------------------------------------------------------
// `deploy_commit`: an app running the new build saying "it works". Unsigned,
// like `notify`, and safe to leave unsigned for the same reason: the device it
// speaks for is the session's, never one the body names.
// ---------------------------------------------------------------------------

fn commit_frame(body: serde_json::Value) -> Frame {
    Frame {
        channel: "update".into(),
        model_id: None,
        ..frame(proto::update::DEPLOY_COMMIT, body)
    }
}

/// Property: an unsigned `deploy_commit` is forwarded to the updater as one
/// `TunToUpdater::Commit`, carrying the session's device id and the body's
/// `request_id`. A `device_id` in the body is ignored. Unsigned is accepted:
/// the frame carries no signature at all and is still forwarded, so it is not
/// one of the signed kinds.
///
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

/// Property: a `deploy_commit` that names no request — absent, empty, or not
/// a string — is answered with an error and reaches neither the updater nor
/// the control plane. There is nothing to confirm without one.
///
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

/// A rename names the device of the session that sent it, never one the body
/// names. Unsigned like `notify`, so the session is all that holds it shut.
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

/// A rename with no name is answered as malformed, not carried out.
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

/// A kind nothing handles still meets the unknown-kind answer; the rename arm
/// did not swallow it.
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

// ---------------------------------------------------------------------------
// `root_response`: signed like a deploy, routed to the updater over
// `card.sock`, never to the control plane. The updater verifies the inner
// signature; this boundary checks the outer one, freshness, the nonce and the
// shape.
// ---------------------------------------------------------------------------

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

    // Unsigned: a bare payload with no signature envelope.
    let effects = send(
        &mut s,
        &mut hub,
        frame("root_response", root_payload("decline", "u1")),
    );
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::ToUpdater(_))),
        "an unsigned root_response reached the updater: {effects:?}"
    );

    // Re-kinded, in both directions.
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

    // Stale. `issued_at` is required on this action, so an unstamped one is
    // refused as a missing field before freshness is asked.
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

    // Replayed: the same nonce twice.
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

// ---------------------------------------------------------------------------
// Asking which models a harness row offers at launch.

fn launch_models_at(nonce: &str, ms: u64) -> serde_json::Value {
    serde_json::json!({"action":"launch_models","harness":"codex","nonce":nonce,"issued_at":ms})
}

/// The nonce a reported refusal carries, having first established there is
/// exactly one refusal and nothing was forwarded.
fn refusal_nonce(effects: &[Effect]) -> Option<&str> {
    only_refusal(effects);
    effects.iter().find_map(|e| match e {
        Effect::ToCp(TunToCp::Refused { nonce, .. }) => Some(nonce.as_deref()),
        _ => None,
    })?
}

/// Answering it can start a Codex process under the operator's credentials,
/// the reason `usage_limits` is signed; once verified it goes to the control
/// plane, which is what can start one.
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

/// A refusal of a verified, parsed command carries that command's nonce, so the
/// phone holding the ask can tell its own refusal from another device's. The
/// three refusals that read the payload are the ones that can say it.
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
    // Signed and well formed but for a surplus field: it does not parse, so
    // there is no command whose nonce could be said to be this one.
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

/// An empty nonce spends nothing, so a correctly signed command carrying one
/// would pass the single-use check and could be replayed for the whole
/// freshness window. Every signed kind but `preview` is refused it at the
/// parse, as malformed, with no nonce on the refusal — and the parse comes
/// before the spend, so the refusal burns nothing.
///
/// The second half sends the same payload with a nonce, and it is not refused
/// as malformed: that is what shows the refusal was the nonce and nothing else
/// about the minimal payload.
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

/// Where the boundary sent a command, in the table's words: one effect, and
/// which process it is bound for.
fn destination(effects: &[Effect]) -> proto::command::Route {
    use proto::command::Route;
    let [effect] = effects else {
        panic!("expected exactly one effect: {effects:?}");
    };
    match effect {
        Effect::ToCp(TunToCp::Inbound { .. }) => Route::ControlPlane,
        Effect::ToCp(TunToCp::OpenApp { .. }) => Route::AppOpen,
        Effect::ToCp(TunToCp::CloseApp { .. }) => Route::AppClose,
        Effect::ToUpdater(_) => Route::Updater,
        Effect::Revoke { .. } => Route::WgHelper,
        Effect::DictateBegin { .. } => Route::Dictation,
        Effect::ListDevices { .. } | Effect::Rename { .. } | Effect::SetNotify { .. } => {
            Route::Tunneld
        }
        other => panic!("not a destination, so the command was refused: {other:?}"),
    }
}

/// One well-formed command of every kind goes where the table says it goes.
///
/// The table and the boundary's own `match` are two descriptions of the same
/// dispatch; this is what keeps them one. A kind the table routes to the
/// updater and the boundary hands to the control plane — or the reverse — fails
/// here by name.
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
