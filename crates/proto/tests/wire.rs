use proto::link::{CpToTun, TunToCp};
use proto::push::{NotifyKind, PushKind};
use proto::wire::{ClientMsg, Hello, ServerMsg};

#[test]
fn notify_accepts_old_payloads_and_preserves_a_name() {
    let old = serde_json::json!({
        "op": "notify", "device_id": null, "model_id": "m1", "kind": "approval_requested"
    });
    let decoded: CpToTun = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), old);
    let mut named = old;
    named["name"] = "Garden".into();
    let decoded: CpToTun = serde_json::from_value(named.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), named);
}

#[test]
fn tagged_json_shapes_are_stable() {
    let s = serde_json::to_string(&ClientMsg::Subscribe {
        channel: "trace/m1".into(),
        after_seq: 7,
        tail: 100,
    })
    .unwrap();
    assert_eq!(
        s,
        r#"{"op":"subscribe","channel":"trace/m1","after_seq":7,"tail":100}"#
    );

    let h = serde_json::to_string(&Hello::Resume { v: 2 }).unwrap();
    assert_eq!(h, r#"{"op":"resume","v":2}"#);

    // A newer control plane may send a word no `PushKind` names. It encodes
    // to the same bytes and decodes back to the same message.
    let unrecognised = CpToTun::Notify {
        device_id: None,
        model_id: Some("m1".into()),
        kind: NotifyKind::from_word("approval_pending"),
        name: None,
    };
    let n = serde_json::to_string(&unrecognised).unwrap();
    assert_eq!(
        n,
        r#"{"op":"notify","device_id":null,"model_id":"m1","kind":"approval_pending"}"#
    );
    assert_eq!(serde_json::from_str::<CpToTun>(&n).unwrap(), unrecognised);

    let known = serde_json::to_string(&CpToTun::Notify {
        device_id: None,
        model_id: None,
        kind: PushKind::TraceStoreFailed.into(),
        name: None,
    })
    .unwrap();
    assert_eq!(
        known,
        r#"{"op":"notify","device_id":null,"model_id":null,"kind":"trace_store_failed"}"#
    );
}

#[test]
fn roundtrips() {
    let msgs = [
        serde_json::to_string(&ServerMsg::ReplayGap {
            channel: "trace/m1".into(),
            missing_from: 3,
            missing_to: 7,
        })
        .unwrap(),
        serde_json::to_string(&TunToCp::RangeRequest {
            device_id: "d1".into(),
            channel: "trace/m1".into(),
            from_seq: 3,
            to_seq: 7,
            from_part: 0,
            ask: 0,
        })
        .unwrap(),
    ];
    let g: ServerMsg = serde_json::from_str(&msgs[0]).unwrap();
    let r: TunToCp = serde_json::from_str(&msgs[1]).unwrap();
    assert!(matches!(
        g,
        ServerMsg::ReplayGap {
            missing_from: 3,
            missing_to: 7,
            ..
        }
    ));
    assert!(matches!(
        r,
        TunToCp::RangeRequest {
            from_seq: 3,
            to_seq: 7,
            ..
        }
    ));
}

use proto::wire::PairPayload;

#[test]
fn hello_pair_states_only_a_version_and_payload_roundtrips() {
    // `Hello::Pair` carries no secrets. The token and identity travel inside
    // the encrypted third handshake message as the `PairPayload` below. The
    // greeting carries only the version, in the clear, so the server can
    // answer a refusal with a sentence instead of closing the socket.
    assert_eq!(
        serde_json::to_string(&Hello::Pair { v: 2 }).unwrap(),
        r#"{"op":"pair","v":2}"#
    );
    let p = PairPayload {
        token: "tok".into(),
        name: "iphone".into(),
        sign_pub: "ab".repeat(32),
        pop: "c2ln".into(),
    };
    let round: PairPayload = serde_json::from_slice(&serde_json::to_vec(&p).unwrap()).unwrap();
    assert_eq!(round, p);
}

/// Every app built before the `v` field existed sends this greeting. A missing
/// version must not fail the parse, because the server can answer an
/// unparsed greeting only by closing the connection. It must not read as zero
/// either, because the number appears in the sentence the operator acts on.
#[test]
fn a_greeting_with_no_version_reads_as_the_version_before_the_field() {
    let pair: Hello = serde_json::from_str(r#"{"op":"pair"}"#).unwrap();
    assert_eq!(pair.version(), 1);
    let resume: Hello = serde_json::from_str(r#"{"op":"resume"}"#).unwrap();
    assert_eq!(resume.version(), 1);
}

/// A client newer than the server may greet it with fields the server does
/// not define. The greeting still parses, so the server can answer with a
/// sentence instead of dropping the connection.
#[test]
fn a_greeting_from_a_newer_client_still_parses() {
    let h: Hello =
        serde_json::from_str(r#"{"op":"resume","v":99,"capabilities":["something"]}"#).unwrap();
    assert_eq!(h.version(), 99);
}

#[test]
fn set_push_subscription_tags_correctly() {
    let cm = ClientMsg::SetPushSubscription {
        subscription: "{}".into(),
    };
    assert_eq!(
        serde_json::to_value(&cm).unwrap()["op"],
        "set_push_subscription"
    );
}

#[test]
fn a_frame_carries_its_piece_number_and_omits_it_when_whole() {
    let whole = proto::frame::Frame {
        v: 1,
        channel: "trace/x-01".into(),
        model_id: None,
        seq: 7,
        ts: 1,
        kind: "trace".into(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({"a": 1})),
        blob_ref: None,
        part: None,
        parts: None,
    };
    // A whole record omits `part` and `parts`, so an older app that reads
    // them as absent reads the correct value, not a default.
    let text = serde_json::to_string(&whole).unwrap();
    assert!(
        !text.contains("part"),
        "a whole record must not mention parts: {text}"
    );

    let piece = proto::frame::Frame {
        part: Some(1),
        parts: Some(3),
        ..whole.clone()
    };
    let back = proto::frame::decode(&proto::frame::encode(&piece).unwrap()).unwrap();
    assert_eq!(back.part, Some(1));
    assert_eq!(back.parts, Some(3));
}

#[test]
fn a_range_request_defaults_to_the_start_of_its_first_record() {
    let msg: proto::wire::ClientMsg = serde_json::from_str(
        r#"{"op":"range_request","channel":"trace/x-01","from_seq":2,"to_seq":9}"#,
    )
    .unwrap();
    match msg {
        proto::wire::ClientMsg::RangeRequest {
            from_part,
            from_seq,
            ..
        } => {
            assert_eq!((from_seq, from_part), (2, 0));
        }
        other => panic!("expected a range request, got {other:?}"),
    }
}

/// A request id is optional both ways: a peer that predates it writes the old
/// shape byte for byte and reads a message without it as `None`.
#[test]
fn a_range_request_id_is_echoed_on_history_and_absent_from_the_old_shapes() {
    let old_request =
        r#"{"op":"range_request","channel":"trace/m1","from_seq":2,"to_seq":9,"from_part":0}"#;
    let old_history = r#"{"op":"history","channel":"trace/m1","frames":[]}"#;
    for (old, with_rid) in [
        (
            old_request,
            r#"{"op":"range_request","channel":"trace/m1","from_seq":2,"to_seq":9,"from_part":0,"rid":7}"#,
        ),
        (
            old_history,
            r#"{"op":"history","channel":"trace/m1","frames":[],"rid":7}"#,
        ),
    ] {
        for json in [old, with_rid] {
            let client = serde_json::from_str::<ClientMsg>(json);
            let server = serde_json::from_str::<ServerMsg>(json);
            let back = match (client, server) {
                (Ok(m), _) => serde_json::to_string(&m).unwrap(),
                (_, Ok(m)) => serde_json::to_string(&m).unwrap(),
                (Err(e), _) => panic!("{json} did not parse: {e}"),
            };
            assert_eq!(back, json);
        }
    }
}

/// An enrolled device's app is not updated with the server, and an app built
/// before the `tail` field existed sends a subscribe without it. That
/// subscribe must still request the whole channel, not an empty one.
#[test]
fn a_subscribe_without_a_tail_still_asks_for_everything() {
    let m: ClientMsg =
        serde_json::from_str(r#"{"op":"subscribe","channel":"trace/m1","after_seq":0}"#).unwrap();
    match m {
        ClientMsg::Subscribe {
            tail, after_seq, ..
        } => {
            assert_eq!(tail, 0);
            assert_eq!(after_seq, 0);
        }
        other => panic!("expected a subscribe, got {other:?}"),
    }
}

/// An older peer on either side of the link writes no `ask`, and `tunneld` and
/// the control plane drop a line they cannot parse with a warning. An absent
/// key therefore reads as `0`, which means "uncorrelated" and sends the reply
/// by the device route.
#[test]
fn an_ask_absent_from_the_wire_reads_as_zero() {
    let req: TunToCp = serde_json::from_str(
        r#"{"op":"tail_request","device_id":"d1","channel":"trace/m1","after_seq":0,"tail":3}"#,
    )
    .unwrap();
    assert!(
        matches!(req, TunToCp::TailRequest { ask: 0, .. }),
        "{req:?}"
    );
    let range: TunToCp = serde_json::from_str(
        r#"{"op":"range_request","device_id":"d1","channel":"trace/m1","from_seq":1,"to_seq":2,"from_part":0}"#,
    )
    .unwrap();
    assert!(
        matches!(range, TunToCp::RangeRequest { ask: 0, .. }),
        "{range:?}"
    );
    let tail: CpToTun = serde_json::from_str(
        r#"{"op":"tail","device_id":"d1","channel":"trace/m1","frames":[],"missing_from":0,"missing_to":0}"#,
    )
    .unwrap();
    assert!(matches!(tail, CpToTun::Tail { ask: 0, .. }), "{tail:?}");
    let history: CpToTun = serde_json::from_str(
        r#"{"op":"history","device_id":"d1","channel":"trace/m1","frames":[]}"#,
    )
    .unwrap();
    assert!(
        matches!(history, CpToTun::History { ask: 0, .. }),
        "{history:?}"
    );
}

/// The app reads this exact shape to learn that a tail served from the store
/// has been relayed in full. An older app drops an op it does not know.
#[test]
fn tail_complete_has_its_wire_shape() {
    assert_eq!(
        serde_json::to_string(&ServerMsg::TailComplete {
            channel: "trace/m1".into(),
        })
        .unwrap(),
        r#"{"op":"tail_complete","channel":"trace/m1"}"#
    );
}

#[test]
fn pair_request_hello_states_only_a_version_and_its_refusals_are_a_closed_list() {
    use proto::wire::{PairRefusal, PairRequestPayload};
    let h = Hello::PairRequest { v: 2 };
    assert_eq!(
        serde_json::to_string(&h).unwrap(),
        r#"{"op":"pair_request","v":2}"#
    );
    assert_eq!(h.version(), 2);
    let p = PairRequestPayload {
        code: "012345".into(),
        sign_pub: "aa".into(),
        pop: "bb".into(),
    };
    let back: PairRequestPayload =
        serde_json::from_slice(&serde_json::to_vec(&p).unwrap()).unwrap();
    assert_eq!(back, p);
    // No catch-all arm: a variant left out of ALL fails to compile.
    fn listed(r: PairRefusal) -> bool {
        match r {
            PairRefusal::NoSession
            | PairRefusal::WrongPeer
            | PairRefusal::Busy
            | PairRefusal::Limit
            | PairRefusal::Expired => PairRefusal::ALL.contains(&r),
        }
    }
    let words: Vec<&str> = PairRefusal::ALL
        .iter()
        .map(|r| {
            assert!(listed(*r));
            r.as_wire()
        })
        .collect();
    assert_eq!(
        words,
        ["no_session", "wrong_peer", "busy", "limit", "expired"]
    );
    for r in PairRefusal::ALL {
        let msg = ServerMsg::PairRefused { reason: r };
        assert_eq!(
            serde_json::to_string(&msg).unwrap(),
            format!(r#"{{"op":"pair_refused","reason":"{}"}}"#, r.as_wire())
        );
    }
}

fn link_frame() -> proto::frame::Frame {
    proto::frame::Frame {
        v: proto::frame::PROTO_V,
        channel: "control".into(),
        model_id: Some("m1".into()),
        seq: 4,
        ts: 1,
        kind: "read".into(),
        content_type: "application/json".into(),
        body: Some(serde_json::json!({ "nonce": "n1" })),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

/// The position of each daemon-link message, with no catch-all arm, so a new
/// variant fails to compile here until it has an exemplar below.
fn cp_to_tun_position(m: &CpToTun) -> usize {
    match m {
        CpToTun::Deliver { .. } => 0,
        CpToTun::History { .. } => 1,
        CpToTun::Tail { .. } => 2,
        CpToTun::Direct { .. } => 3,
        CpToTun::PreviewMinted { .. } => 4,
        CpToTun::AppReady { .. } => 5,
        CpToTun::AppRefused { .. } => 6,
        CpToTun::AppStopped { .. } => 7,
        CpToTun::Notify { .. } => 8,
    }
}

fn tun_to_cp_position(m: &TunToCp) -> usize {
    match m {
        TunToCp::Inbound { .. } => 0,
        TunToCp::RangeRequest { .. } => 1,
        TunToCp::TailRequest { .. } => 2,
        TunToCp::OpenApp { .. } => 3,
        TunToCp::CloseApp { .. } => 4,
        TunToCp::ConnectionGone { .. } => 5,
        TunToCp::AppRelayFailed { .. } => 6,
        TunToCp::Refused { .. } => 7,
    }
}

fn every_cp_to_tun() -> Vec<CpToTun> {
    vec![
        CpToTun::Deliver {
            channel: "trace/m1".into(),
            frame: link_frame(),
        },
        CpToTun::History {
            device_id: "d1".into(),
            channel: "trace/m1".into(),
            frames: vec![link_frame()],
            ask: 9,
        },
        CpToTun::Tail {
            device_id: "d1".into(),
            channel: "trace/m1".into(),
            frames: vec![link_frame()],
            missing_from: 1,
            missing_to: 3,
            ask: 9,
        },
        CpToTun::Direct {
            device_id: "d1".into(),
            frame: link_frame(),
        },
        CpToTun::PreviewMinted {
            device_id: "d1".into(),
            model_id: "m1".into(),
            token: "ab".repeat(32),
            kind: proto::payload::PREVIEW_KIND_PDF.into(),
            nonce: Some("n1".into()),
            native: None,
        },
        CpToTun::AppReady {
            device_id: "d1".into(),
            conn: 2,
            nonce: Some("n1".into()),
            model_id: "m1".into(),
            path: "site".into(),
            name: "Site".into(),
            port: 9000,
            started: true,
            manifest: Some(false),
        },
        CpToTun::AppRefused {
            device_id: "d1".into(),
            conn: 2,
            nonce: Some("n1".into()),
            model_id: "m1".into(),
            path: "site".into(),
            reason: proto::app::AppRefusal::NotReady,
            detail: Some("detail".into()),
        },
        CpToTun::AppStopped { port: 9000 },
        CpToTun::Notify {
            device_id: Some("d1".into()),
            model_id: Some("m1".into()),
            kind: PushKind::TraceStoreFailed.into(),
            name: Some("Garden".into()),
        },
    ]
}

fn every_tun_to_cp() -> Vec<TunToCp> {
    vec![
        TunToCp::Inbound {
            device_id: "d1".into(),
            frame: link_frame(),
        },
        TunToCp::RangeRequest {
            device_id: "d1".into(),
            channel: "trace/m1".into(),
            from_seq: 1,
            to_seq: 3,
            from_part: 0,
            ask: 9,
        },
        TunToCp::TailRequest {
            device_id: "d1".into(),
            channel: "trace/m1".into(),
            after_seq: 0,
            tail: 3,
            ask: 9,
        },
        TunToCp::OpenApp {
            device_id: "d1".into(),
            conn: 2,
            frame: link_frame(),
            tunel_origin: "https://10.7.0.1:8443".into(),
        },
        TunToCp::CloseApp {
            device_id: "d1".into(),
            conn: 2,
            frame: link_frame(),
        },
        TunToCp::ConnectionGone { conn: 2 },
        TunToCp::AppRelayFailed {
            port: 9000,
            reason: proto::app::AppRefusal::PortUnavailable,
        },
        TunToCp::Refused {
            device_id: "d1".into(),
            command: proto::link::RefusedCommand::ALL[0],
            reason: proto::link::RefusalReason::ALL[0],
            model_id: Some("m1".into()),
            nonce: Some("n1".into()),
        },
    ]
}

/// Add a field this build does not define to the message and to every frame
/// it carries, as a newer daemon on the other end of the link would.
fn with_fields_from_a_newer_peer(mut value: serde_json::Value) -> serde_json::Value {
    let object = value.as_object_mut().unwrap();
    for frame in object
        .iter_mut()
        .filter(|(key, _)| *key == "frame" || *key == "frames")
        .flat_map(|(_, v)| match v {
            serde_json::Value::Array(frames) => frames.iter_mut().collect::<Vec<_>>(),
            one => vec![one],
        })
    {
        frame["added_by_a_newer_peer"] = serde_json::json!({ "nested": [1, 2] });
    }
    object.insert("added_by_a_newer_peer".into(), serde_json::json!("word"));
    value
}

/// The two daemons are deployed together, but the control plane restarts
/// before `tunneld` in a deploy and either can be older for a while. A line
/// either cannot parse is dropped with a warning, so a field added to a link
/// message must never make the other side drop the whole message. Every
/// variant, in both directions, still reads the fields it knows.
#[test]
fn every_daemon_link_message_accepts_fields_it_does_not_define() {
    let cp_to_tun = every_cp_to_tun();
    let positions: Vec<usize> = cp_to_tun.iter().map(cp_to_tun_position).collect();
    assert_eq!(positions, (0..positions.len()).collect::<Vec<_>>());
    for msg in cp_to_tun {
        let grown = with_fields_from_a_newer_peer(serde_json::to_value(&msg).unwrap());
        let read: CpToTun = serde_json::from_value(grown.clone())
            .unwrap_or_else(|e| panic!("{grown} was refused: {e}"));
        assert_eq!(read, msg, "{grown}");
    }
    let tun_to_cp = every_tun_to_cp();
    let positions: Vec<usize> = tun_to_cp.iter().map(tun_to_cp_position).collect();
    assert_eq!(positions, (0..positions.len()).collect::<Vec<_>>());
    for msg in tun_to_cp {
        let grown = with_fields_from_a_newer_peer(serde_json::to_value(&msg).unwrap());
        let read: TunToCp = serde_json::from_value(grown.clone())
            .unwrap_or_else(|e| panic!("{grown} was refused: {e}"));
        assert_eq!(read, msg, "{grown}");
    }
}
