//! What the control plane does with a question a resident is blocked on.

use proto::testing::{window, WAIT};
use std::io::{BufRead, BufReader};
use std::sync::Arc;
use std::time::Duration;
use tunel_cp::adapter::CpToShim;
use tunel_cp::approval::{ApprovalCard, ApprovalRequest, Decision};
use tunel_cp::daemon::{Answered, Cp, Resolution, APPROVAL_EXPIRY};
use tunel_cp::launcher::ChildLauncher;
use tunel_cp::store::TraceStore;
use tunel_cp::testing::{deliver_and_settle, CpBuilder};

/// A control plane with nowhere to launch anything, which is all these tests
/// need: every one of them puts a request in by hand. `Cp::open` rather than
/// `Cp::new` so no adapter socket is bound and no singleton claimed — the shim
/// side is stood up per test with `TestCp::connect_shim`.
fn test_cp() -> tunel_cp::testing::TestCp {
    let t = CpBuilder::new_temp();
    t.collect_link();
    t
}

/// The on-disk path a channel maps to under the store's own naming — not a
/// plain path join, since a channel like `trace/tunel-abcd` is
/// percent-encoded rather than treated as a path separator. `store_dir` is a
/// test *input* (`cp.cfg.store_dir`); this reads it the same way `TraceStore`
/// itself does.
fn store_path(cp: &tunel_cp::testing::TestCp, channel: &str) -> std::path::PathBuf {
    TraceStore::open(&cp.cfg.store_dir, u64::MAX)
        .unwrap()
        .channel_path(channel)
}

/// Registers a bare running resident directly against the registry these
/// tests' control plane opens, bypassing `start_resident` — every test here
/// puts its own approval requests in by hand, and `models_body` only carries
/// rows for residents the registry already knows about.
fn register_running(tmp: &std::path::Path, model_id: &str) {
    register_in(tmp, model_id, tunel_cp::registry::ResidentState::Running);
}

fn register_in(tmp: &std::path::Path, model_id: &str, state: tunel_cp::registry::ResidentState) {
    let mut registry =
        tunel_cp::registry::Registry::load_or_create(&tmp.join("registry.json")).unwrap();
    registry
        .insert(tunel_cp::registry::ResidentRecord {
            model_id: model_id.to_string(),
            unit: tunel_cp::launcher::unit_for(model_id),
            dir: std::path::PathBuf::from(format!("/nonexistent/{model_id}")),
            mandate_path: std::path::PathBuf::from(format!("/nonexistent/{model_id}/mandate.md")),
            session_id: None,
            state,
            last_trace_ts: proto::frame::now_ms(),
            disk_bytes: 0,
            reason: None,
            created_at: proto::frame::now_ms(),
            state_since: proto::frame::now_ms(),
            legacy_declared_at: None,
            marks_owed: Vec::new(),
            imported_through: None,
            import_owed: None,
            harness: proto::harness::Harness::ClaudeCode,
            last_seen_turn_id: None,
            harness_model: None,
            provider: None,
            name: String::new(),
            parent_id: None,
            origin: proto::payload::ResidentOrigin::Operator,
            capabilities: proto::payload::ResidentCapabilities {
                coordinator: false,
                can_spawn: false,
            },
            execution: Default::default(),
        })
        .unwrap();
}

fn request_fixture() -> ApprovalRequest {
    ApprovalRequest {
        request_id: "r1".into(),
        tool_use_id: Some("t1".into()),
        tool_name: "Bash".into(),
        display_name: "Bash".into(),
        description: Some("Say hi".into()),
        reason: Some("rule".into()),
        card: ApprovalCard::Permission {
            input: serde_json::json!({ "command": "echo hi" }),
        },
        // Empty deliberately: a later test asserts that an offer the request
        // never made is not applied, which means nothing if the request offers
        // something.
        suggestions: vec![],
        input: serde_json::json!({ "command": "echo hi" }),
    }
}

/// Reads one line the control plane wrote to a shim, or fails the test.
///
/// Bounded, because the control plane holds its end of this pair open for the
/// whole test: a decision that is never written would otherwise leave this
/// waiting for an EOF that cannot come, and a test that hangs says far less
/// than one that fails.
fn next_shim_message(sock: &mut BufReader<std::os::unix::net::UnixStream>) -> CpToShim {
    sock.get_ref()
        .set_read_timeout(Some(WAIT))
        .expect("read timeout");
    let mut line = String::new();
    sock.read_line(&mut line)
        .expect("the control plane wrote nothing to the resident");
    assert!(
        !line.is_empty(),
        "the control plane wrote nothing to the resident"
    );
    serde_json::from_str(&line).expect("a message the shim understands")
}

/// Whether the control plane said nothing at all to a resident's shim.
///
/// Instantaneous: every caller runs after the work that would have written has
/// finished — [`deliver_and_settle`] waits out the worker — so anything sent is
/// already buffered. Without that wait this would report "nothing" about a
/// decision that was merely still on its way.
fn shim_said_nothing(sock: &mut BufReader<std::os::unix::net::UnixStream>) -> bool {
    sock.get_ref().set_nonblocking(true).expect("non-blocking");
    let mut line = String::new();
    let read = sock.read_line(&mut line);
    sock.get_ref()
        .set_nonblocking(false)
        .expect("blocking again");
    match read {
        // The control plane holds its end open for the whole test, so this is
        // the shim side having closed with nothing on it.
        Ok(0) => true,
        Ok(_) => {
            eprintln!("the control plane wrote to the resident: {line}");
            false
        }
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            true
        }
        Err(err) => panic!("the shim socket could not be read: {err}"),
    }
}

#[test]
fn a_pending_request_is_recorded_published_and_resolvable_once() {
    let cp = test_cp();
    // Registered but never read from: a decision only counts as delivered when
    // there is a socket to write it to, and these assertions are about the
    // pending set rather than about what the harness did with it.
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    let published = cp.records("approval_request");
    assert_eq!(published.len(), 1);
    assert_eq!(published[0]["request_id"], "r1");
    assert_eq!(published[0]["tool_name"], "Bash");
    assert_eq!(published[0]["reason"], "rule");
    assert_eq!(published[0]["card"]["card"], "permission");
    assert_eq!(published[0]["card"]["input"]["command"], "echo hi");

    // Resolving once succeeds; resolving the same request again does not, so a
    // double tap on a slow link cannot answer twice.
    assert_eq!(
        cp.resolve_approval("tunel-abcd", "r1", Decision::Declined, Answered::ByDevice),
        Resolution::Resolved
    );
    assert_eq!(
        cp.resolve_approval("tunel-abcd", "r1", Decision::Declined, Answered::ByDevice),
        Resolution::NotPending
    );

    // And the answer is in the transcript exactly once, beside the question.
    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["request_id"], "r1");
    assert_eq!(resolved[0]["outcome"], "declined");
}

/// The record is what a phone that reconnects replays, so it has to be in the
/// store and not only in the outbox — and in the transcript's own order,
/// between the records the harness produced around it.
#[test]
fn the_card_is_stored_in_the_transcript_between_the_records_around_it() {
    let cp = test_cp();
    cp.record_trace("tunel-abcd", serde_json::json!({ "type": "assistant" }))
        .expect("a record before");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");
    cp.record_trace("tunel-abcd", serde_json::json!({ "type": "user" }))
        .expect("a record after");

    let path = store_path(&cp, "trace/tunel-abcd");
    let stored: Vec<serde_json::Value> = std::fs::read_to_string(&path)
        .expect("the channel file")
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).expect("a stored frame"))
        .collect();
    let subtypes: Vec<String> = stored
        .iter()
        .map(|f| {
            let body = &f["body"];
            body["subtype"]
                .as_str()
                .unwrap_or_else(|| body["type"].as_str().unwrap_or("?"))
                .to_string()
        })
        .collect();
    assert_eq!(subtypes, ["assistant", "approval_request", "user"]);
}

/// A resident blocked on a person is a resident nobody is watching, so the ask
/// goes out on the same per-session notification path a message uses.
#[test]
fn a_request_wakes_the_devices_that_asked_about_this_session() {
    let cp = test_cp();
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");
    assert!(
        cp.notifications()
            .contains(&("approval_requested".to_string(), Some("tunel-abcd".into()))),
        "no push was queued for the session that is waiting: {:?}",
        cp.notifications()
    );
}

#[test]
fn an_unanswered_request_expires_rather_than_waiting_forever() {
    let cp = test_cp();
    let shim = cp.connect_shim("tunel-abcd");
    let mut shim = BufReader::new(shim);
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    // Not yet: a sweep that answers on sight would deny every request the
    // moment it arrived.
    cp.sweep_expired_approvals();
    assert!(cp.records("approval_resolved").is_empty());

    tunel_cp::testing::age_pending_approvals(&cp, APPROVAL_EXPIRY + Duration::from_secs(1));
    cp.sweep_expired_approvals();
    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["outcome"], "expired");
    // And it is gone: a swept request cannot then be answered.
    assert_eq!(
        cp.resolve_approval("tunel-abcd", "r1", Decision::Declined, Answered::ByDevice),
        Resolution::NotPending
    );

    // The point of the expiry is the harness, not the record: it is blocked
    // until something is written to it.
    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided {
            request_id,
            decision,
            ..
        } => {
            assert_eq!(request_id, "r1");
            assert_eq!(decision, Decision::Expired);
        }
        other => panic!("expected a decision, got {other:?}"),
    }
}

#[test]
fn a_resident_that_dies_takes_its_pending_requests_with_it() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    let _other_shim = cp.connect_shim("tunel-efgh");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");
    // Another resident's request must survive: the set is keyed by model and
    // request id, and one death cannot answer for every session at once.
    let mut other = request_fixture();
    other.request_id = "r2".into();
    cp.on_approval_requested("tunel-efgh".into(), other)
        .expect("recorded");

    cp.drop_pending_approvals("tunel-abcd");

    assert_eq!(
        cp.resolve_approval("tunel-abcd", "r1", Decision::Declined, Answered::ByDevice),
        Resolution::NotPending
    );
    assert_eq!(
        cp.resolve_approval("tunel-efgh", "r2", Decision::Declined, Answered::ByDevice),
        Resolution::Resolved
    );
}

/// The whole loop's payload: what reaches the harness is the decision, carrying
/// back the input the request arrived with, so the shim needs no memory of what
/// it forwarded.
#[test]
fn a_decision_reaches_the_resident_with_the_input_it_asked_about() {
    let cp = test_cp();
    let shim = cp.connect_shim("tunel-abcd");
    let mut shim = BufReader::new(shim);
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    assert_eq!(
        cp.resolve_approval(
            "tunel-abcd",
            "r1",
            Decision::Answer {
                reply: "Spaces".into(),
                note: None,
            },
            Answered::ByDevice
        ),
        Resolution::Resolved
    );

    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided {
            request_id,
            decision,
            input,
        } => {
            assert_eq!(request_id, "r1");
            assert_eq!(
                decision,
                Decision::Answer {
                    reply: "Spaces".into(),
                    note: None,
                }
            );
            assert_eq!(input, serde_json::json!({ "command": "echo hi" }));
        }
        other => panic!("expected a decision, got {other:?}"),
    }

    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["outcome"], "answered");
    assert_eq!(resolved[0]["reply"], "Spaces");
}

/// A harness that has stopped reading its socket is not a harness that is
/// gone. If a decision that never got through were treated as delivered, the
/// request would be out of the pending set — so no sweep would ever expire it —
/// and the resident would wait on a control response that was dropped, while
/// the transcript said it had been answered.
#[test]
fn a_decision_that_does_not_reach_the_resident_leaves_the_request_answerable() {
    let cp = test_cp();
    // Held, never read. The write below fills the socket buffer and then waits
    // out its bound, which is what a busy harness does to a real shim write.
    let mut stalled = cp.connect_stalled_shim("tunel-abcd", Duration::from_millis(200));

    // Larger than the socket will take in one go, so the write blocks on a
    // reader instead of disappearing into the kernel's buffer.
    let mut request = request_fixture();
    request.input = serde_json::json!({ "command": "x".repeat(4 * 1024 * 1024) });
    cp.on_approval_requested("tunel-abcd".into(), request)
        .expect("recorded");

    let began = std::time::Instant::now();
    assert_eq!(
        cp.resolve_approval(
            "tunel-abcd",
            "r1",
            Decision::Allow { suggestion: None },
            Answered::ByDevice
        ),
        Resolution::NotDelivered,
        "a decision that never reached the resident was reported as delivered"
    );
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "the write was not bounded: {:?}",
        began.elapsed()
    );

    // Nothing in the transcript claims the harness was answered.
    assert!(
        cp.records("approval_resolved").is_empty(),
        "the transcript recorded an answer the resident never received"
    );

    // The harness catches up and starts reading again. A second tap now gets
    // through — and that it *can* is the assertion that matters: it is only
    // possible if the request went back into the pending set. Asking whether a
    // resolve returns `false` would prove nothing here, since a request that
    // was dropped answers `false` too.
    let (reading, is_reading) = std::sync::mpsc::channel();
    let drain = std::thread::spawn(move || {
        // Bounded, so this thread ends with the test rather than sitting on a
        // socket whose other end is held open for the process's whole life.
        stalled.set_read_timeout(Some(WAIT)).expect("read timeout");
        let mut sink = [0u8; 64 * 1024];
        reading.send(()).expect("say the reader is up");
        while matches!(std::io::Read::read(&mut stalled, &mut sink), Ok(n) if n > 0) {}
    });
    is_reading
        .recv_timeout(WAIT)
        .expect("the drain never started");

    assert_eq!(
        cp.resolve_approval("tunel-abcd", "r1", Decision::Declined, Answered::ByDevice),
        Resolution::Resolved,
        "the request was not pending after its decision failed to reach the resident, \
         so nothing could answer it and nothing could expire it"
    );
    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1, "{resolved:?}");
    assert_eq!(resolved[0]["outcome"], "declined");
    drain.join().expect("the drain thread");
}

/// The store-failure branch: a request whose card cannot be made durable is one
/// the operator will never be shown, so the resident is answered rather than
/// left holding it.
#[test]
fn a_request_that_cannot_be_recorded_is_answered_and_not_left_pending() {
    use std::os::unix::fs::PermissionsExt as _;

    let cp = test_cp();
    let shim = cp.connect_shim("tunel-abcd");
    let mut shim = BufReader::new(shim);

    // The store can no longer take a new channel file, which is what a trace
    // store that has failed looks like from here.
    let store = cp.dir.path().join("store");
    let readable = std::fs::Permissions::from_mode(0o555);
    let writable = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(&store, readable).expect("make the store read-only");
    let outcome = cp.on_approval_requested("tunel-abcd".into(), request_fixture());
    // Restored before any assertion, so a failure here does not leave a
    // temporary directory nothing can clean up.
    std::fs::set_permissions(&store, writable).expect("make the store writable again");

    assert!(
        outcome.is_err(),
        "an approval request nothing could record was reported as held"
    );
    assert_eq!(
        cp.resolve_approval("tunel-abcd", "r1", Decision::Declined, Answered::ByDevice),
        Resolution::NotPending,
        "a request that could not be recorded was left pending"
    );
    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided {
            request_id,
            decision,
            ..
        } => {
            assert_eq!(request_id, "r1");
            assert_eq!(
                decision,
                Decision::Expired,
                "the resident was not told the request had gone nowhere"
            );
        }
        other => panic!("expected a decision, got {other:?}"),
    }
}

/// An allow says in the transcript whether the harness's own offer travelled
/// with it, so an operator is never left believing a rule was written when the
/// decision carried none.
#[test]
fn an_allow_records_whether_a_suggestion_went_with_it() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");
    assert_eq!(
        cp.resolve_approval(
            "tunel-abcd",
            "r1",
            Decision::Allow { suggestion: None },
            Answered::ByDevice
        ),
        Resolution::Resolved
    );

    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["outcome"], "allowed");
    assert_eq!(resolved[0]["suggestion_applied"], serde_json::json!(false));
    // Nothing was answered, so nothing claims to have been said.
    assert_eq!(resolved[0]["reply"], serde_json::Value::Null);
}

/// The card is the one screen whose text talks a person into granting
/// authority, so what it is drawn from is pinned as a whole rather than field
/// by field: a record that grew a field would reach the phone unmeasured, and
/// one that lost a field would draw as a blank where the operator expects to
/// read what they are agreeing to.
///
/// `description` and `reason` are sent as explicit nulls when the harness gave
/// none, which is the shape the app has always been handed; they are not
/// omitted.
#[test]
fn a_card_carries_exactly_the_fields_the_phone_draws_it_from() {
    let cp = test_cp();
    let mut bare = request_fixture();
    bare.description = None;
    bare.reason = None;
    cp.on_approval_requested("tunel-abcd".into(), bare)
        .expect("recorded");

    let published = cp.records("approval_request");
    assert_eq!(published.len(), 1);
    let record = published[0].as_object().expect("a record object");
    let mut got: Vec<&str> = record.keys().map(String::as_str).collect();
    got.sort_unstable();
    let mut want = vec![
        "type",
        "subtype",
        "request_id",
        "tool_name",
        "display_name",
        "description",
        "reason",
        "card",
        "suggestions",
    ];
    want.sort_unstable();
    assert_eq!(
        got, want,
        "the card was drawn from a different set of fields"
    );
    assert_eq!(published[0]["type"], "tunel");
    assert_eq!(published[0]["subtype"], "approval_request");
    assert_eq!(published[0]["description"], serde_json::Value::Null);
    assert_eq!(published[0]["reason"], serde_json::Value::Null);
    // The card's own discriminant rides inside it, so the view stays a pure
    // function of a typed value and no renderer sniffs tool names.
    assert_eq!(published[0]["card"]["card"], "permission");
    assert_eq!(published[0]["card"]["input"]["command"], "echo hi");
}

/// Each outcome carries exactly the fields it has words for, and nothing else.
///
/// A decline and an expiry say nothing about a reply or about a rule, because
/// neither carried one, and the difference is read by a person: an expiry that
/// arrived carrying a null `reply` beside a declined one would invite the
/// screen — and anyone reading the transcript afterwards — to treat the two as
/// the same kind of answer. They are not. An expiry is the operator being away;
/// a decline is the operator saying no.
///
/// Pinned as the exact key set rather than field by field, so a record that
/// grows a field nobody asked for fails here rather than reaching the phone.
#[test]
fn a_resolution_carries_only_the_fields_its_outcome_has() {
    let cases: Vec<(Decision, &str, Vec<&str>)> = vec![
        (Decision::Declined, "declined", vec![]),
        (Decision::Expired, "expired", vec![]),
        (
            Decision::Answer {
                reply: "Spaces".into(),
                note: None,
            },
            "answered",
            vec!["reply"],
        ),
        (
            Decision::Answer {
                reply: "Spaces".into(),
                note: Some("after the freeze".into()),
            },
            "answered",
            vec!["reply", "note"],
        ),
        (
            Decision::Allow { suggestion: None },
            "allowed",
            vec!["suggestion_applied"],
        ),
    ];
    for (decision, outcome, extra) in cases {
        let cp = test_cp();
        let _shim = cp.connect_shim("tunel-abcd");
        cp.on_approval_requested("tunel-abcd".into(), request_fixture())
            .expect("recorded");
        assert_eq!(
            cp.resolve_approval("tunel-abcd", "r1", decision, Answered::ByDevice),
            Resolution::Resolved
        );

        let resolved = cp.records("approval_resolved");
        assert_eq!(resolved.len(), 1, "{outcome}: {resolved:?}");
        assert_eq!(resolved[0]["outcome"], outcome);
        let record = resolved[0].as_object().expect("a record object");
        let mut got: Vec<&str> = record.keys().map(String::as_str).collect();
        got.sort_unstable();
        let mut want = vec!["type", "subtype", "request_id", "outcome"];
        want.extend(extra);
        want.sort_unstable();
        assert_eq!(
            got, want,
            "the {outcome} record carried a different set of fields than it has words for"
        );
    }
}

// --- The decision as it arrives from a device -------------------------------

/// An `approval_response` as it reaches the control plane: `tunneld` has
/// already checked the signature over the envelope, and the payload it covers
/// is the JSON string these tests vary.
///
/// A payload that names no `issued_at` is stamped with the clock here, because
/// a command that says nothing about when it was signed is refused as stale by
/// both daemons and would never reach this end at all — an unstamped fixture
/// would be testing the freshness check rather than the decision it means to
/// vary. A payload that sets the field keeps whatever it set, so a test about
/// freshness can still make one.
fn control_frame(kind: &str, payload: serde_json::Value) -> proto::frame::Frame {
    let keys = proto::identity::Keys::generate();
    let mut payload = payload;
    if let Some(obj) = payload.as_object_mut() {
        obj.entry("issued_at")
            .or_insert_with(|| proto::frame::now_ms().into());
    }
    proto::frame::Frame {
        v: 1,
        channel: "control".into(),
        model_id: None,
        seq: 0,
        ts: 0,
        kind: kind.into(),
        content_type: "application/json".into(),
        body: Some(proto::identity::signed_body(&keys, &payload)),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn acks(cp: &tunel_cp::testing::TestCp) -> Vec<serde_json::Value> {
    cp.bodies("approval_ack")
}

/// Every whole record of kind `approval_ack` this control plane wrote to the
/// link, envelope and all — not just the bodies, because which kind carried a
/// body is part of what the far side reads.
fn ack_frames(cp: &tunel_cp::testing::TestCp) -> Vec<proto::frame::Frame> {
    cp.sent()
        .into_iter()
        .filter_map(|m| match m {
            proto::link::CpToTun::Deliver { frame, .. }
                if frame.kind == proto::payload::APPROVAL_ACK =>
            {
                Some(frame)
            }
            _ => None,
        })
        .collect()
}

/// Every ack this module sends is the body the app parses, read back through
/// the type that declares that shape.
///
/// Three of the four words this module produces are driven here; the fourth,
/// `undelivered`, needs a harness that has stopped reading and is exercised by
/// `a_decision_the_resident_did_not_take_is_acked_as_retryable`. They ask the
/// operator for opposite things, so an ack that arrives unreadable is a card
/// left offering controls that can no longer do anything, or one greyed out
/// while the tap that would work is still available.
///
/// Round-tripped rather than merely parsed: a body that reads into the type
/// but writes back out differently is a shape the two sides have already
/// stopped agreeing on, and only the writing side would know.
#[test]
fn every_approval_ack_is_the_body_the_app_parses() {
    use proto::payload::ServerPayload as _;

    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    // Nothing is pending under this id, so the card is dead: `stale`.
    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "gone", "decision": "decline", "nonce": "n1"
            }),
        ),
    );
    // A word this control plane cannot read: `invalid`, and still pending.
    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "maybe", "nonce": "n2"
            }),
        ),
    );
    // And the tap that works: `resolved`.
    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "decline", "nonce": "n3"
            }),
        ),
    );

    let frames = ack_frames(&cp);
    let mut results: Vec<String> = Vec::new();
    for frame in &frames {
        let ack = proto::payload::ApprovalAck::from_frame(frame)
            .unwrap_or_else(|err| panic!("an ack the app cannot read: {err} in {:?}", frame.body));
        assert_eq!(frame.channel, "control");
        assert_eq!(
            Some(ack.to_body()),
            frame.body,
            "the ack on the wire is not what its own type writes"
        );
        assert_eq!(ack.model_id, "tunel-abcd");
        results.push(ack.result);
    }
    assert_eq!(results, ["stale", "invalid", "resolved"]);
}

/// The signature covers the payload and the action is read from inside it, so a
/// payload signed to stop a resident cannot be re-kinded into an answer.
#[test]
fn a_decision_for_an_action_it_was_not_signed_for_is_refused() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "stop", "model_id": "tunel-abcd", "request_id": "r1",
                "decision": "allow", "nonce": "n1"
            }),
        ),
    );

    assert!(
        cp.records("approval_resolved").is_empty(),
        "a payload signed for a stop answered an approval"
    );
    // Not even an ack: a payload asking for something else is not a decision
    // this server was asked to answer.
    assert_eq!(acks(&cp), Vec::<serde_json::Value>::new());
    // Still pending, so the operator can still answer it properly.
    assert_eq!(
        cp.resolve_approval("tunel-abcd", "r1", Decision::Declined, Answered::ByDevice),
        Resolution::Resolved
    );
}

/// The whole point of the frame: a tap on the phone unblocks the process.
#[test]
fn a_signed_decline_reaches_the_resident_and_is_acked() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "decline", "nonce": "n1"
            }),
        ),
    );

    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided {
            request_id,
            decision,
            input,
        } => {
            assert_eq!(request_id, "r1");
            assert_eq!(decision, Decision::Declined);
            assert_eq!(input, serde_json::json!({ "command": "echo hi" }));
        }
        other => panic!("expected a decision, got {other:?}"),
    }
    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["outcome"], "declined");
    assert_eq!(
        acks(&cp),
        vec![serde_json::json!({
            "model_id": "tunel-abcd", "request_id": "r1", "nonce": "n1",
            "result": "resolved",
        })]
    );
}

/// The operator's words are what the model gets, so they have to survive the
/// trip from the frame to the harness unedited.
#[test]
fn an_answer_carries_the_operators_words_to_the_resident() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "answer", "reply": "Spaces",
                "nonce": "n1"
            }),
        ),
    );

    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided { decision, .. } => assert_eq!(
            decision,
            Decision::Answer {
                reply: "Spaces".into(),
                note: None,
            }
        ),
        other => panic!("expected a decision, got {other:?}"),
    }
    assert_eq!(cp.records("approval_resolved")[0]["reply"], "Spaces");
}

/// The note travels beside the answer, in its own field, all the way to the
/// shim.
///
/// The whole reason it has a field: `reply` is one joined string and the
/// harness adapters take it apart at `", "` to work out which tapped label
/// answered which question. A note folded into `reply` here is cut at its
/// commas on the other side, and any fragment equal to an option's label is
/// filed as a choice the operator never made.
#[test]
fn a_card_level_note_reaches_the_resident_without_becoming_part_of_the_answer() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "answer",
                "reply": "Postgres, Later",
                "note": "after the freeze, not before",
                "nonce": "n1"
            }),
        ),
    );

    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided { decision, .. } => assert_eq!(
            decision,
            Decision::Answer {
                reply: "Postgres, Later".into(),
                note: Some("after the freeze, not before".into()),
            }
        ),
        other => panic!("expected a decision, got {other:?}"),
    }
}

/// A note can be sent on its own.
///
/// On a card whose every question offers options there was no way to say "none
/// of these, do this instead" without tapping something the operator did not
/// mean. The blank-answer refusal is narrowed rather than removed: what it
/// refuses is a card sent back with nothing in it at all.
#[test]
fn a_note_travels_on_its_own_when_nothing_was_tapped() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "answer", "reply": "",
                "note": "after the freeze", "nonce": "n1"
            }),
        ),
    );

    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided { decision, .. } => assert_eq!(
            decision,
            Decision::Answer {
                reply: String::new(),
                note: Some("after the freeze".into()),
            }
        ),
        other => panic!("expected a decision, got {other:?}"),
    }
    assert_eq!(
        acks(&cp),
        vec![serde_json::json!({
            "model_id": "tunel-abcd", "request_id": "r1", "nonce": "n1",
            "result": "resolved",
        })]
    );
}

/// The record such an answer leaves: the note, and no reply at all.
///
/// An empty reply is not words the operator wrote, so writing `""` into the
/// field the row draws the answer from would put an empty answer in their
/// transcript. It matters beyond tidiness on a secret card, where the presence
/// of words is what decides whether anything was withheld — reporting a
/// withheld answer where none was given tells the operator something they
/// never said is being kept from them.
#[test]
fn a_note_sent_alone_records_the_note_and_no_answer() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), secret_question_fixture())
        .expect("recorded");

    assert_eq!(
        cp.resolve_approval(
            "tunel-abcd",
            "r1",
            Decision::Answer {
                reply: "   ".into(),
                note: Some("not from this phone".into()),
            },
            Answered::ByDevice
        ),
        Resolution::Resolved
    );

    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["note"], "not from this phone");
    assert_eq!(resolved[0].get("reply"), None);
    assert_eq!(
        resolved[0].get("answer_withheld"),
        None,
        "an answer nobody gave was reported as one this tunnel kept back"
    );
}

/// The rule that was narrowed and not removed: a card sent back with nothing
/// in it at all is still a malfunction rather than a decision.
#[test]
fn an_answer_with_neither_words_nor_a_note_is_still_refused() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "answer", "reply": "  ",
                "note": "   ", "nonce": "n1"
            }),
        ),
    );

    assert!(
        shim_said_nothing(&mut shim),
        "an answer with nothing in it at all reached the resident as a decision"
    );
    assert!(cp.records("approval_resolved").is_empty());
    assert_eq!(
        acks(&cp),
        vec![serde_json::json!({
            "model_id": "tunel-abcd", "request_id": "r1", "nonce": "n1",
            "result": "invalid",
        })]
    );
}

/// A note of nothing but whitespace is not a note.
///
/// An empty one and an absent one mean the same thing, and they have to arrive
/// at the harness the same way: the marking the shim adds is a sentence the
/// model reads, so a card carrying an empty note would tell the model the
/// operator remarked on it when they did not.
#[test]
fn a_note_of_whitespace_arrives_as_no_note_at_all() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "answer", "reply": "Spaces",
                "note": "   ", "nonce": "n1"
            }),
        ),
    );

    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided { decision, .. } => assert_eq!(
            decision,
            Decision::Answer {
                reply: "Spaces".into(),
                note: None,
            }
        ),
        other => panic!("expected a decision, got {other:?}"),
    }
}

/// An answer with nothing in it tells the model nothing at all, and would reach
/// it as a deny message that stops after its prefix. It is a malfunction, not a
/// decision: the card stays on the phone waiting, and the model is told nothing
/// rather than told no.
///
/// The distinction matters for the same reason the expiry is not a decline. A
/// refusal the operator never made is one the model reads as an instruction, and
/// a model that reads a malfunction as a refusal stops doing what it was in fact
/// never told not to do.
#[test]
fn an_answer_with_no_words_leaves_the_request_pending() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "answer", "reply": "   ",
                "nonce": "n1"
            }),
        ),
    );

    // Nothing was said to the resident at all — not a decline, and not an
    // answer with nothing in it.
    assert!(
        shim_said_nothing(&mut shim),
        "a blank answer reached the resident as a decision the operator never made"
    );
    assert!(
        cp.records("approval_resolved").is_empty(),
        "the transcript recorded an outcome for an answer that carried no words"
    );
    // The same `invalid` an unreadable decision word gets: the phone does not
    // sit on a card it believes it has answered.
    assert_eq!(
        acks(&cp),
        vec![serde_json::json!({
            "model_id": "tunel-abcd", "request_id": "r1", "nonce": "n1",
            "result": "invalid",
        })]
    );
    // And it is still there to be answered properly.
    assert_eq!(
        cp.resolve_approval("tunel-abcd", "r1", Decision::Declined, Answered::ByDevice),
        Resolution::Resolved,
        "a blank answer took the request with it"
    );
}

/// An `answer` with no `reply` field at all is the same malfunction as one whose
/// reply is blank — there are no words either way — and is refused the same way.
///
/// Kept as its own test because the two are distinguishable on the wire now that
/// `reply` is optional in the signed payload, and a reader should be able to see
/// that both were considered rather than that one was overlooked.
#[test]
fn an_answer_with_no_reply_field_leaves_the_request_pending() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "answer", "nonce": "n1"
            }),
        ),
    );

    assert!(
        shim_said_nothing(&mut shim),
        "an answer carrying no reply reached the resident as a decision"
    );
    assert!(cp.records("approval_resolved").is_empty());
    assert_eq!(
        acks(&cp),
        vec![serde_json::json!({
            "model_id": "tunel-abcd", "request_id": "r1", "nonce": "n1",
            "result": "invalid",
        })]
    );
    assert_eq!(
        cp.resolve_approval("tunel-abcd", "r1", Decision::Declined, Answered::ByDevice),
        Resolution::Resolved,
        "an answer with no reply took the request with it"
    );
}

/// The harness's own offer goes back to it, so "don't ask again" means what the
/// harness meant by it.
#[test]
fn an_offer_the_request_made_travels_to_the_harness() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    let offer = serde_json::json!({
        "type": "addRules",
        "rules": [{ "toolName": "Bash", "ruleContent": "echo:*" }],
        "behavior": "allow",
        "destination": "localSettings"
    });
    let mut request = request_fixture();
    request.suggestions = vec![offer.clone()];
    cp.on_approval_requested("tunel-abcd".into(), request)
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "allow", "suggestion": offer,
                "nonce": "n1"
            }),
        ),
    );

    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided { decision, .. } => assert_eq!(
            decision,
            Decision::Allow {
                suggestion: Some(offer.clone())
            },
            "the harness's own offer did not travel back with the allow"
        ),
        other => panic!("expected a decision, got {other:?}"),
    }
    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved[0]["outcome"], "allowed");
    assert_eq!(resolved[0]["suggestion_applied"], serde_json::json!(true));
}

/// The phone returns one of the harness's own offers. Anything else is a rule
/// the tunnel would be inventing, and the tunnel writes no policy.
#[test]
fn a_suggestion_the_request_did_not_offer_is_not_sent_to_the_harness() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    // The fixture offers nothing, so the rule below was never on offer.
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "allow",
                "suggestion": { "type": "addRules",
                                "rules": [{ "toolName": "Bash", "ruleContent": "*" }],
                                "behavior": "allow", "destination": "localSettings" },
                "nonce": "n1"
            }),
        ),
    );

    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided { decision, .. } => assert_eq!(
            decision,
            Decision::Allow { suggestion: None },
            "a rule the harness never offered was written into its settings"
        ),
        other => panic!("expected a decision, got {other:?}"),
    }
    // The allow still stands — the operator allowed it — and the transcript
    // says no rule went with it rather than leaving the operator believing one
    // was written.
    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["outcome"], "allowed");
    assert_eq!(
        resolved[0]["suggestion_applied"],
        serde_json::Value::Bool(false)
    );
}

/// An offer is the harness's own JSON and this control plane reads none of it.
/// It is carried to the phone in the card and compared whole when it comes
/// back, so anything that normalised it — reordered its keys, re-typed its
/// numbers, dropped a field it did not recognise — would stop the comparison
/// matching and quietly turn every "don't ask again" into an allow with no rule.
///
/// The shape here is deliberately awkward: nested arrays, a float, a null, a
/// bool, non-ASCII text, and a field no version of this server has ever heard
/// of. None of it is validated, and that hole is deliberate; the equality is
/// what stands in for validating it.
#[test]
fn an_offer_of_any_shape_matches_and_reaches_the_harness_unchanged() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    let offer = serde_json::json!({
        "type": "addRules",
        "behavior": "allow",
        "destination": "localSettings",
        "rules": [{
            "toolName": "Bash",
            "ruleContent": "echo:*",
            "nested": { "depth": [1, 2.5, null, true, "ünïcode ✓"] }
        }],
        "a_field_this_server_has_never_heard_of": { "kept": [] }
    });
    let mut request = request_fixture();
    request.suggestions = vec![offer.clone()];
    cp.on_approval_requested("tunel-abcd".into(), request)
        .expect("recorded");

    // The card the phone draws carries the offer exactly as the harness wrote
    // it; a phone returning anything else is what the comparison is for.
    assert_eq!(
        cp.records("approval_request")[0]["suggestions"],
        serde_json::json!([offer])
    );

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "allow", "suggestion": offer,
                "nonce": "n1"
            }),
        ),
    );

    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided { decision, .. } => assert_eq!(
            decision,
            Decision::Allow {
                suggestion: Some(offer.clone())
            },
            "an offer the harness made did not come back to it whole"
        ),
        other => panic!("expected a decision, got {other:?}"),
    }
    assert_eq!(
        cp.records("approval_resolved")[0]["suggestion_applied"],
        serde_json::json!(true)
    );
}

/// The other side of the same comparison: one value different anywhere inside
/// is a different offer, and the allow goes through carrying no rule at all.
///
/// This is what a normalising layer would break silently — the offer would go
/// on matching something, and a rule the harness never made would be written
/// into the operator's settings.
#[test]
fn an_offer_differing_in_one_nested_value_is_not_the_offer_that_was_made() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    let offered = serde_json::json!({
        "type": "addRules",
        "behavior": "allow",
        "destination": "localSettings",
        "rules": [{ "toolName": "Bash", "ruleContent": "echo:*" }]
    });
    let mut returned = offered.clone();
    returned["rules"][0]["ruleContent"] = serde_json::json!("*");
    let mut request = request_fixture();
    request.suggestions = vec![offered];
    cp.on_approval_requested("tunel-abcd".into(), request)
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "allow", "suggestion": returned,
                "nonce": "n1"
            }),
        ),
    );

    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided { decision, .. } => assert_eq!(
            decision,
            Decision::Allow { suggestion: None },
            "a rule one character away from the harness's own was written as if it were it"
        ),
        other => panic!("expected a decision, got {other:?}"),
    }
    assert_eq!(
        cp.records("approval_resolved")[0]["suggestion_applied"],
        serde_json::json!(false)
    );
}

/// Two failures that ask the operator for opposite things must not arrive as
/// one word. Nothing is pending here, so the card is stale and tapping it again
/// can never work.
#[test]
fn a_decision_for_a_request_nobody_is_holding_is_acked_as_stale() {
    let cp = test_cp();

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "decline", "nonce": "n1"
            }),
        ),
    );

    assert_eq!(
        acks(&cp),
        vec![serde_json::json!({
            "model_id": "tunel-abcd", "request_id": "r1", "nonce": "n1",
            "result": "stale",
        })]
    );
    assert!(cp.records("approval_resolved").is_empty());
}

/// The other failure: the request is still pending and the harness did not take
/// the answer, so a second tap is exactly the right thing to do. Told `stale`,
/// a phone would grey out the only control that could still work.
#[test]
fn a_decision_the_resident_did_not_take_is_acked_as_retryable() {
    let cp = test_cp();
    // Held, never read, so the write below fills the socket and waits out its
    // bound — what a busy harness does to a real shim write.
    let _stalled = cp.connect_stalled_shim("tunel-abcd", Duration::from_millis(200));
    let mut request = request_fixture();
    // Larger than the socket will take in one go.
    request.input = serde_json::json!({ "command": "x".repeat(4 * 1024 * 1024) });
    cp.on_approval_requested("tunel-abcd".into(), request)
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "decline", "nonce": "n1"
            }),
        ),
    );

    assert_eq!(
        acks(&cp),
        vec![serde_json::json!({
            "model_id": "tunel-abcd", "request_id": "r1", "nonce": "n1",
            "result": "undelivered",
        })]
    );
    assert!(
        cp.records("approval_resolved").is_empty(),
        "the transcript recorded an answer the resident never received"
    );
}

/// A word this control plane does not know is not a decision. Nothing is sent
/// to the harness and the request stays pending, so the operator can still
/// answer it — and the ack says so rather than leaving the phone on a card it
/// believes it has answered.
#[test]
fn a_decision_word_the_control_plane_does_not_know_leaves_the_request_pending() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "maybe", "nonce": "n1"
            }),
        ),
    );

    assert_eq!(
        acks(&cp),
        vec![serde_json::json!({
            "model_id": "tunel-abcd", "request_id": "r1", "nonce": "n1",
            "result": "invalid",
        })]
    );
    assert!(cp.records("approval_resolved").is_empty());
    assert_eq!(
        cp.resolve_approval("tunel-abcd", "r1", Decision::Declined, Answered::ByDevice),
        Resolution::Resolved,
        "a decision nobody could read took the request with it"
    );
}

#[test]
fn a_write_grant_response_never_resolves_or_reaches_a_harness_permission() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "target_kind": "write_grant",
                "decision": "allow", "nonce": "n-write-grant"
            }),
        ),
    );

    assert_eq!(
        acks(&cp),
        vec![serde_json::json!({
            "model_id": "tunel-abcd", "request_id": "r1",
            "nonce": "n-write-grant", "result": "invalid"
        })]
    );
    assert!(cp.records("approval_resolved").is_empty());
    assert_eq!(
        cp.pending_approval_counts().get("tunel-abcd"),
        Some(&1),
        "a write grant must not consume the harness permission request"
    );
    assert!(shim_said_nothing(&mut shim));

    // An older signed response omits target_kind and retains the permission
    // interpretation, as does the explicit compatibility default.
    deliver_and_settle(
        &cp.cp,
        "d1",
        control_frame(
            "approval_response",
            serde_json::json!({
                "action": "approval_response", "model_id": "tunel-abcd",
                "request_id": "r1", "decision": "decline", "nonce": "n-legacy"
            }),
        ),
    );
    assert_eq!(
        cp.records("approval_resolved").len(),
        1,
        "the legacy/default target still follows the harness permission path"
    );
    assert_eq!(
        cp.pending_approval_counts().get("tunel-abcd"),
        None,
        "the legacy response did not resolve the request"
    );
    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided {
            request_id,
            decision,
            ..
        } => {
            assert_eq!(request_id, "r1");
            assert_eq!(decision, Decision::Declined);
        }
        other => panic!("expected the default-target decision, got {other:?}"),
    }
}

// --- Visibility on the activity map ------------------------------------

/// A resident blocked for fifteen minutes on a person must not read the same
/// as one that is only thinking. The map carries the count, and does not wait
/// out a whole heartbeat to say so in either direction.
#[test]
fn a_pending_request_marks_the_row_and_leaves_it_the_moment_it_resolves() {
    let cp = test_cp();
    register_running(cp.dir.path(), "tunel-abcd");
    let _shim = cp.connect_shim("tunel-abcd");

    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    let published = cp.bodies("models");
    assert_eq!(
        published.len(),
        1,
        "the map was not republished when the request arrived: {published:?}"
    );
    let models = published.last().unwrap()["models"].as_array().unwrap();
    let row = models
        .iter()
        .find(|m| m["id"] == "tunel-abcd")
        .expect("the registered resident's row");
    assert_eq!(row["pending_approvals"], 1);

    assert_eq!(
        cp.resolve_approval("tunel-abcd", "r1", Decision::Declined, Answered::ByDevice),
        Resolution::Resolved
    );

    let published = cp.bodies("models");
    assert_eq!(
        published.len(),
        2,
        "the map was not republished when the request resolved: {published:?}"
    );
    let models = published.last().unwrap()["models"].as_array().unwrap();
    let row = models
        .iter()
        .find(|m| m["id"] == "tunel-abcd")
        .expect("the registered resident's row");
    assert!(
        row.get("pending_approvals").is_none(),
        "a resolved request left a stale count on the row: {row:?}"
    );
}

// --- Across a restart of the control plane ----------------------------------

/// A daemon that owns its adapter socket, which is what makes it the process
/// responsible for what residents are blocked on. `CpBuilder::open`
/// (`Cp::open`) deliberately is not used here: a one-shot CLI holds an empty
/// map it never fills, and a snapshot of that would erase the daemon's.
/// `CpBuilder::bind` (`Cp::new`) is the constructor that claims the singleton
/// and binds the adapter socket, which is what a restart of this daemon has to
/// contend for on the second call.
fn daemon_cp(tmp: &std::path::Path) -> Arc<Cp> {
    CpBuilder::new(tmp)
        .launcher(Arc::new(ChildLauncher::default()))
        .bind()
}

/// The documented way to ship a code change is `systemctl --user restart
/// tunel-cp`. Residents are transient units of their own and do not go with it,
/// and the shim treats a closed adapter socket as something to redial — so a
/// harness blocked on a question is still blocked when the daemon comes back,
/// and only a control response can release it. Held only in memory, the pending
/// set is empty afterwards: the phone replays the card from the trace, the tap
/// comes back "there is no longer anything to answer here", and the resident is
/// wedged for as long as it lives.
#[test]
fn a_question_a_resident_is_blocked_on_survives_a_restart_of_the_control_plane() {
    let tmp = tempfile::tempdir().unwrap();
    register_running(tmp.path(), "tunel-abcd");
    {
        let first = daemon_cp(tmp.path());
        tunel_cp::testing::on_approval_requested(&first, "tunel-abcd".into(), request_fixture())
            .expect("recorded");
        assert_eq!(
            tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")),
            [("tunel-abcd".to_string(), "r1".to_string())]
        );
    }
    // The daemon goes; the resident does not.
    let cp = daemon_cp(tmp.path());
    assert_eq!(
        tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")),
        [("tunel-abcd".to_string(), "r1".to_string())],
        "the restart forgot what its resident was blocked on"
    );

    // The shim redials, as it is written to, and the operator answers the card
    // the phone has been showing all along.
    let mut shim = BufReader::new(tunel_cp::testing::connect_shim(&cp, "tunel-abcd"));
    assert_eq!(
        tunel_cp::testing::resolve_approval(
            &cp,
            "tunel-abcd",
            "r1",
            Decision::Declined,
            Answered::ByDevice
        ),
        Resolution::Resolved,
        "a card that survived the restart could not be answered"
    );
    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided {
            request_id,
            decision,
            input,
        } => {
            assert_eq!(request_id, "r1");
            assert_eq!(decision, Decision::Declined);
            // Carried across whole: the input is what an allow hands back to
            // the harness, so a request restored without it is not answerable.
            assert_eq!(input, serde_json::json!({ "command": "echo hi" }));
        }
        other => panic!("expected a decision, got {other:?}"),
    }
}

/// The other half of the clock: the fifteen minutes are counted from when the
/// resident asked, on a wall clock, so a restart neither restarts the window
/// nor loses it.
#[test]
fn a_restored_question_keeps_the_clock_it_was_asked_on() {
    let tmp = tempfile::tempdir().unwrap();
    register_running(tmp.path(), "tunel-abcd");
    {
        let first = daemon_cp(tmp.path());
        tunel_cp::testing::on_approval_requested(&first, "tunel-abcd".into(), request_fixture())
            .expect("recorded");
        tunel_cp::testing::age_pending_approvals(&first, APPROVAL_EXPIRY + Duration::from_secs(1));
    }
    let cp = daemon_cp(tmp.path());
    // `daemon_cp` builds a bare `Arc<Cp>` through `Cp::new`, for the real
    // adapter socket a restart test needs — which `CpBuilder` does not give —
    // so the collector is wired up here rather than through `test_cp()`.
    let link = tunel_cp::testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );
    tunel_cp::testing::sweep_expired_approvals(&cp);
    let resolved = link.records("approval_resolved");
    assert_eq!(
        resolved.len(),
        1,
        "a request already past its window came back with its clock reset: {resolved:?}"
    );
    assert_eq!(resolved[0]["outcome"], "expired");
}

/// Restoring is not resurrecting. A question whose resident is confirmed down
/// has nothing left to answer it, and carrying it forward would have the sweep
/// write `expired` into the transcript for a harness that was killed — the
/// model told nobody was there, when in fact it was never told anything.
#[test]
fn a_question_whose_resident_did_not_come_back_is_not_restored() {
    for state in [
        tunel_cp::registry::ResidentState::Stopped,
        tunel_cp::registry::ResidentState::HandedOff,
        tunel_cp::registry::ResidentState::HandingOff,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        register_running(tmp.path(), "tunel-abcd");
        {
            let first = daemon_cp(tmp.path());
            tunel_cp::testing::on_approval_requested(
                &first,
                "tunel-abcd".into(),
                request_fixture(),
            )
            .expect("recorded");
        }
        register_in(tmp.path(), "tunel-abcd", state);

        let cp = daemon_cp(tmp.path());
        let link = tunel_cp::testing::collect(
            cp.clone(),
            std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
        );
        assert!(
            tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")).is_empty(),
            "a question was carried across a restart for a resident recorded {state:?}"
        );
        tunel_cp::testing::age_pending_approvals(&cp, APPROVAL_EXPIRY + Duration::from_secs(1));
        tunel_cp::testing::sweep_expired_approvals(&cp);
        assert!(
            link.records("approval_resolved").is_empty(),
            "a resident recorded {state:?} had an expiry written for it"
        );
    }
}

/// A record that is not there at all belongs to a resident that was removed,
/// and its trace file went with it. Restoring the question would have the sweep
/// recreate the very channel file the removal deleted.
#[test]
fn a_question_whose_record_is_gone_is_not_restored() {
    let tmp = tempfile::tempdir().unwrap();
    register_running(tmp.path(), "tunel-abcd");
    {
        let first = daemon_cp(tmp.path());
        tunel_cp::testing::on_approval_requested(&first, "tunel-abcd".into(), request_fixture())
            .expect("recorded");
    }
    let mut registry =
        tunel_cp::registry::Registry::load_or_create(&tmp.path().join("registry.json")).unwrap();
    registry.remove("tunel-abcd").unwrap();
    drop(registry);

    let _cp = daemon_cp(tmp.path());
    assert!(
        tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")).is_empty(),
        "a removed resident's question came back"
    );
}

// --- A shim that is not registered ------------------------------------------

/// A shim that is not in the map is not a harness that is gone: it redials, and
/// the daemon's own connection-close handling refuses to write a resident off
/// from a dropped connection for exactly that reason. Answered as though it
/// were, the request leaves the pending set — so no sweep can ever expire it —
/// while a live harness goes on waiting on a control response nothing wrote.
///
/// `daemon_cp` rather than `test_cp()`: the assertion below reads the disk
/// mirror, which only a control plane holding the singleton (`Cp::new`) ever
/// writes to — see `daemon_cp`'s own comment.
#[test]
fn a_decision_that_finds_no_shim_stays_pending_rather_than_resolving() {
    let tmp = tempfile::tempdir().unwrap();
    let cp = daemon_cp(tmp.path());
    let link = tunel_cp::testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );
    tunel_cp::testing::on_approval_requested(&cp, "tunel-abcd".into(), request_fixture())
        .expect("recorded");

    assert_eq!(
        tunel_cp::testing::resolve_approval(
            &cp,
            "tunel-abcd",
            "r1",
            Decision::Declined,
            Answered::ByDevice
        ),
        Resolution::NotDelivered,
        "a decision nothing was listening for was reported as delivered"
    );
    assert!(
        link.records("approval_resolved").is_empty(),
        "the transcript recorded an answer no harness received"
    );
    assert_eq!(
        tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")),
        [("tunel-abcd".to_string(), "r1".to_string())],
        "the request was not left answerable once the shim came back"
    );

    // The shim redials and the same tap gets through, which is what the
    // `undelivered` ack asks the operator to do.
    let mut shim = BufReader::new(tunel_cp::testing::connect_shim(&cp, "tunel-abcd"));
    assert_eq!(
        tunel_cp::testing::resolve_approval(
            &cp,
            "tunel-abcd",
            "r1",
            Decision::Declined,
            Answered::ByDevice
        ),
        Resolution::Resolved
    );
    match next_shim_message(&mut shim) {
        CpToShim::ApprovalDecided { request_id, .. } => assert_eq!(request_id, "r1"),
        other => panic!("expected a decision, got {other:?}"),
    }
}

/// The sweep is the sharp edge, because no operator is involved: if the
/// fifteen-minute mark falls while no shim is registered, an entry that is put
/// back is one every later sweep finds again and puts back again, forever.
/// Nothing is owed to a request that old, so it goes whatever the write did.
///
/// `daemon_cp` rather than `test_cp()`, for the same reason as the test above:
/// the assertion reads the disk mirror, which only a singleton-holding control
/// plane writes to.
#[test]
fn an_expiry_releases_a_request_even_with_no_shim_to_tell() {
    let tmp = tempfile::tempdir().unwrap();
    let cp = daemon_cp(tmp.path());
    let link = tunel_cp::testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );
    tunel_cp::testing::on_approval_requested(&cp, "tunel-abcd".into(), request_fixture())
        .expect("recorded");
    tunel_cp::testing::age_pending_approvals(&cp, APPROVAL_EXPIRY + Duration::from_secs(1));

    tunel_cp::testing::sweep_expired_approvals(&cp);
    assert!(
        tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")).is_empty(),
        "an expiry with nothing listening left the request to be swept again forever"
    );
    // The record is still written: a card that left the pending set without one
    // would go on offering the operator controls that can no longer do anything.
    let resolved = link.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["outcome"], "expired");

    // And a second sweep has nothing left to say, so the transcript does not
    // fill with one expiry per pass.
    tunel_cp::testing::sweep_expired_approvals(&cp);
    assert_eq!(
        link.records("approval_resolved").len(),
        1,
        "the sweep kept re-answering a request it had already released"
    );
}

// --- `pending` must never be held behind the mirror's file lock ------------

/// Pins the invariant `daemon/approvals.rs`'s own struct doc states: the
/// in-memory pending map is never held while waiting on the mirror's
/// cross-process file lock. `save_pending` is written to take that file
/// lock first and `pending` only long enough to copy — reversing the two is
/// exactly the mutation a prior round's review applied by hand, and nothing
/// in this suite caught it until this test existed.
///
/// The mechanism: `flock` is held per open file description, not per
/// process — `tests/registry.rs`'s
/// `two_concurrent_writers_both_survive_and_the_file_still_parses` already
/// relies on the same fact — so a second `PendingStore::load_or_create` on
/// the same path blocks a thread in *this* process exactly as it would
/// block a second process. That stands in for the one-shot CLI
/// (`tunel-cp handoff`, `stop --interrupt`) that can hold the real mirror
/// lock while this daemon is still live, without needing to spawn one.
///
/// Three threads:
/// - A takes the mirror's file lock directly and parks, standing in for
///   that one-shot CLI.
/// - B makes a real approval request. `on_approval_requested` must
///   eventually reach the same file lock inside `save_pending`, so it
///   blocks behind A on any version of the lock order.
/// - C makes a read-only call, `pending_approval_counts`, which never
///   touches `pending_lock` or the file at all. A read must not care what a
///   save in flight is doing, so it has to complete promptly regardless of
///   B — *unless* B is holding `pending` itself while blocked on A, which
///   is exactly the forbidden inversion.
///
/// C's completion is awaited with a bounded `recv_timeout`, not a blocking
/// `join()`: under the inversion this must fail an assertion, not hang the
/// suite.
#[test]
fn a_read_of_the_pending_map_never_waits_behind_the_mirrors_file_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let cp = daemon_cp(tmp.path());
    let mirror_path = tunel_cp::pending::path_beside(&tmp.path().join("registry.json"));

    // A: the external holder of the mirror's file lock.
    let (holding_tx, holding_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let a = std::thread::spawn(move || {
        let store = tunel_cp::pending::PendingStore::load_or_create(&mirror_path)
            .expect("A could not take the mirror's file lock");
        holding_tx.send(()).expect("say A is holding the lock");
        let _ = release_rx.recv();
        drop(store);
    });
    holding_rx
        .recv_timeout(WAIT)
        .expect("A never took the mirror's file lock");

    // B: blocks behind A inside `save_pending`, on any correct or mutated
    // version of it alike — reaching the file lock at all is not what this
    // test is about.
    let b_cp = cp.clone();
    let b = std::thread::spawn(move || {
        tunel_cp::testing::on_approval_requested(&b_cp, "tunel-abcd".into(), request_fixture())
            .expect("recorded once A released the file lock");
    });
    // A head start, kept as a window: B blocking inside `flock` emits nothing
    // to wait on, and a read that could observe it is exactly the call under
    // test. What B does first is on the order of microseconds.
    window(Duration::from_millis(300), "B reaches the file lock");

    // C: read-only, and must never wait on a save in flight.
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let c_cp = cp.clone();
    let c = std::thread::spawn(move || {
        let _ = done_tx.send(tunel_cp::testing::pending_approval_counts(&c_cp));
    });
    let outcome = done_rx.recv_timeout(WAIT);

    // Release A regardless of the outcome, so nothing here is left hanging
    // — a bounded assertion failure is the point, not a hung suite.
    let _ = release_tx.send(());
    b.join().expect("B");
    c.join().expect("C");
    a.join().expect("A");

    assert!(
        outcome.is_ok(),
        "a read-only count of the pending map waited on A's mirror-file-lock hold; \
         `pending` was held across the mirror's file lock, which is exactly the \
         inversion `Approvals`'s own invariant forbids"
    );
}

// --- An answer to a secret question is not written down --------------------

/// A question whose answer is a secret, as the harness poses one: the flag is
/// on the question, inside the tool input, and nothing about the *answer*
/// distinguishes it from any other string.
fn secret_question_fixture() -> ApprovalRequest {
    ApprovalRequest {
        request_id: "r1".into(),
        tool_use_id: Some("t1".into()),
        tool_name: "AskUserQuestion".into(),
        display_name: "AskUserQuestion".into(),
        description: None,
        reason: None,
        card: ApprovalCard::Question {
            questions: vec![tunel_cp::approval::ApprovalQuestion {
                // The card's own flag, not the model's: both harnesses expect the
                // client to offer the free-text answer. False here keeps these
                // exemplars' bytes exactly as they were.
                is_other: false,
                header: "Credential".into(),
                question: "What is the deploy passphrase?".into(),
                multi_select: false,
                options: vec![],
                is_secret: true,
            }],
        },
        suggestions: vec![],
        input: serde_json::json!({
            "questions": [{
                "header": "Credential",
                "question": "What is the deploy passphrase?",
                "isSecret": true,
                "options": []
            }]
        }),
    }
}

/// The resolved record is persisted to the trace store and broadcast to every
/// enrolled device. This is the only place that can keep a secret out of it:
/// the shim never writes this record, and cannot stop the daemon writing one.
#[test]
fn a_secret_answer_is_never_written_into_the_trace() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), secret_question_fixture())
        .expect("recorded");

    assert_eq!(
        cp.resolve_approval(
            "tunel-abcd",
            "r1",
            Decision::Answer {
                reply: "hunter2".into(),
                note: None,
            },
            Answered::ByDevice
        ),
        Resolution::Resolved
    );

    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    let shown = serde_json::to_string(&resolved[0]).expect("a record");
    assert!(
        !shown.contains("hunter2"),
        "a secret answer was persisted: {shown}"
    );
    assert_eq!(resolved[0]["answer_withheld"], true);
    assert_eq!(resolved[0]["outcome"], "answered");
}

/// The operator's note about the card is written into their own trace.
///
/// Asked directly, they chose to see it there. The choice was put to them with
/// its consequence in the option's own words: unlike a per-question answer, a
/// note belongs to no question, so nothing can decide whether it was meant to
/// be secret — it is always written down.
#[test]
fn the_operators_note_is_written_into_the_record_they_read_back() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    assert_eq!(
        cp.resolve_approval(
            "tunel-abcd",
            "r1",
            Decision::Answer {
                reply: "Spaces".into(),
                note: Some("neither — use the existing one".into()),
            },
            Answered::ByDevice
        ),
        Resolution::Resolved
    );

    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["reply"], "Spaces");
    assert_eq!(resolved[0]["note"], "neither — use the existing one");
}

/// The consequence of that choice, stated as a test rather than left to be
/// discovered: a card whose question was marked secret keeps the *answer* out
/// of the trace and writes the note anyway.
///
/// The withholding rule reads the question, and a note belongs to no question,
/// so there is nothing here that could decide the note was meant to be kept
/// back. The card says so beside the box on a card that has a secret question,
/// which is the only place the operator can be told before they type.
#[test]
fn a_note_beside_a_secret_answer_is_written_while_the_answer_is_not() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), secret_question_fixture())
        .expect("recorded");

    assert_eq!(
        cp.resolve_approval(
            "tunel-abcd",
            "r1",
            Decision::Answer {
                reply: "hunter2".into(),
                note: Some("the one in the vault".into()),
            },
            Answered::ByDevice
        ),
        Resolution::Resolved
    );

    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    let shown = serde_json::to_string(&resolved[0]).expect("a record");
    assert!(
        !shown.contains("hunter2"),
        "a secret answer was persisted: {shown}"
    );
    assert_eq!(resolved[0]["answer_withheld"], true);
    assert_eq!(resolved[0]["note"], "the one in the vault");
}

/// A decision that carried no note says nothing about one, rather than saying
/// there was an empty one: the field is what the row draws a note from, and a
/// present-but-empty one would draw a blank line under every answer.
#[test]
fn an_answer_with_no_note_carries_no_note_field() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    assert_eq!(
        cp.resolve_approval(
            "tunel-abcd",
            "r1",
            Decision::Answer {
                reply: "Spaces".into(),
                note: None,
            },
            Answered::ByDevice
        ),
        Resolution::Resolved
    );

    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].get("note"), None);
}

/// The withholding keys on the question, not on every answer: an ordinary
/// answer is what the operator reads back when they open the session later,
/// and losing it would cost the account of what they said.
#[test]
fn an_ordinary_answer_is_still_written_in_full() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    assert_eq!(
        cp.resolve_approval(
            "tunel-abcd",
            "r1",
            Decision::Answer {
                reply: "Spaces".into(),
                note: None,
            },
            Answered::ByDevice
        ),
        Resolution::Resolved
    );

    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["reply"], "Spaces");
    assert_eq!(
        resolved[0].get("answer_withheld"),
        None,
        "an ordinary answer claimed something had been kept back"
    );
}

/// A decline carries no words at all, so there is nothing to withhold — and
/// saying an answer was withheld would tell the operator that words they never
/// typed are being kept from them.
#[test]
fn declining_a_secret_question_claims_nothing_was_withheld() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), secret_question_fixture())
        .expect("recorded");

    assert_eq!(
        cp.resolve_approval("tunel-abcd", "r1", Decision::Declined, Answered::ByDevice),
        Resolution::Resolved
    );

    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["outcome"], "declined");
    assert_eq!(
        resolved[0].get("answer_withheld"),
        None,
        "a decline reported an answer as withheld when none was ever given"
    );
}

/// The card and the request input both describe the same question, and only
/// one of them decides whether the answer may be written down.
///
/// The card is a projection, built for the screen, and it now carries a
/// secrecy flag of its own so the app can draw a field that does not echo.
/// That makes it the half a later change is likeliest to reach for, and
/// reaching for it would be wrong: the card is what a device is *shown*, and
/// the request's input is what the harness *said*. These two build the pair
/// divergently — which a harness cannot produce, since the card is projected
/// from the input beside it — so that each one names the source it read.
#[test]
fn a_secret_the_harness_asked_for_is_withheld_even_when_the_card_does_not_say_so() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    let mut request = secret_question_fixture();
    let ApprovalCard::Question { questions } = &mut request.card else {
        panic!("the fixture is a question card");
    };
    questions[0].is_secret = false;
    cp.on_approval_requested("tunel-abcd".into(), request)
        .expect("recorded");

    assert_eq!(
        cp.resolve_approval(
            "tunel-abcd",
            "r1",
            Decision::Answer {
                reply: "hunter2".into(),
                note: None,
            },
            Answered::ByDevice
        ),
        Resolution::Resolved
    );

    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    let shown = serde_json::to_string(&resolved[0]).expect("a record");
    assert!(
        !shown.contains("hunter2"),
        "the withholding read the card instead of the question the harness asked: {shown}"
    );
    assert_eq!(resolved[0]["answer_withheld"], true);
}

/// The other direction of the same claim: a card marked secret over an input
/// that asked for no such thing does not make the tunnel keep words back.
///
/// Withholding on the card's say-so would look harmless — it keeps *more*
/// quiet — but it would move the source of truth onto the half of the pair a
/// device is shown, and it would lose the operator the account of what they
/// said on a question nobody marked.
#[test]
fn a_card_marked_secret_over_a_question_that_was_not_keeps_nothing_back() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    let mut request = request_fixture();
    request.card = ApprovalCard::Question {
        questions: vec![tunel_cp::approval::ApprovalQuestion {
            header: "Indentation".into(),
            question: "Tabs or spaces?".into(),
            is_other: false,
            multi_select: false,
            options: vec![],
            is_secret: true,
        }],
    };
    cp.on_approval_requested("tunel-abcd".into(), request)
        .expect("recorded");

    assert_eq!(
        cp.resolve_approval(
            "tunel-abcd",
            "r1",
            Decision::Answer {
                reply: "Spaces".into(),
                note: None,
            },
            Answered::ByDevice
        ),
        Resolution::Resolved
    );

    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["reply"], "Spaces");
    assert_eq!(
        resolved[0].get("answer_withheld"),
        None,
        "the card's own flag decided what the trace keeps"
    );
}

// --- A request the harness took back ---------------------------------------

/// A harness can abandon a question it asked: a turn ends, or is interrupted,
/// and the request it was blocked on is gone. Nothing else here resolves a
/// request except a device's tap, the expiry sweep and the resident's death, so
/// without this the card sits on the phone asking about work that is over, and
/// a tap on it reaches a request that no longer exists.
#[test]
fn a_withdrawn_request_stops_being_pending_and_the_phone_is_told() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    cp.withdraw_approval("tunel-abcd", "r1");

    assert_eq!(
        cp.pending_approval_counts().get("tunel-abcd").copied(),
        None,
        "the request is still pending after the harness withdrew it"
    );
    // The card is drawn from the trace, so clearing it means a record, not just
    // an empty pending set.
    let resolved = cp.records("approval_resolved");
    assert_eq!(
        resolved.len(),
        1,
        "no resolved record was written for a withdrawal"
    );
    assert_eq!(resolved[0]["request_id"], "r1");
}

/// `expired` would tell the operator they missed a question. Nobody missed
/// anything: the harness took it back.
#[test]
fn a_withdrawal_says_withdrawn_rather_than_borrowing_a_word_that_means_something_else() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    cp.withdraw_approval("tunel-abcd", "r1");

    let resolved = cp.records("approval_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["outcome"], "withdrawn");
    // A withdrawal carries no words and no rule, so it says nothing about
    // either — the same discipline a decline and an expiry are held to.
    let record = resolved[0].as_object().expect("a record object");
    let mut got: Vec<&str> = record.keys().map(String::as_str).collect();
    got.sort_unstable();
    assert_eq!(got, vec!["outcome", "request_id", "subtype", "type"]);
}

/// The operator's thumb was already moving when the harness took the question
/// back. Answering a request that no longer exists must not look like it
/// worked: `stale` is what tells the phone to stop offering the controls.
#[test]
fn a_tap_that_arrives_after_a_withdrawal_is_answered_as_stale() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    cp.withdraw_approval("tunel-abcd", "r1");

    let outcome = cp.resolve_approval(
        "tunel-abcd",
        "r1",
        Decision::Allow { suggestion: None },
        Answered::ByDevice,
    );
    assert!(
        matches!(outcome, Resolution::NotPending),
        "a late tap was treated as a live answer: {outcome:?}"
    );
}

/// The withdrawal is the harness speaking, so there is nothing to write back to
/// it: a control response to a request it has already abandoned is a second
/// answer to a question that is gone.
#[test]
fn a_withdrawal_writes_nothing_back_to_the_harness_that_asked() {
    let cp = test_cp();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    cp.withdraw_approval("tunel-abcd", "r1");

    assert!(
        shim_said_nothing(&mut shim),
        "a withdrawal was answered back to the harness that withdrew it"
    );
}

/// Pending requests are durable and replayed after a link drop, deliberately,
/// so an outage does not answer on the operator's behalf. A withdrawal that
/// only cleared the in-memory map would bring the card back on the next
/// restart, for a request no harness is holding any more.
///
/// `daemon_cp` rather than `test_cp()`: the mirror is written only by a control
/// plane holding the singleton — see `daemon_cp`'s own comment.
#[test]
fn a_withdrawal_is_taken_out_of_the_durable_store_too() {
    let tmp = tempfile::tempdir().unwrap();
    let cp = daemon_cp(tmp.path());
    let _link = tunel_cp::testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );
    tunel_cp::testing::on_approval_requested(&cp, "tunel-abcd".into(), request_fixture())
        .expect("recorded");
    assert_eq!(
        tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")),
        [("tunel-abcd".to_string(), "r1".to_string())],
        "the request was never written down, so this test would pass on nothing"
    );

    cp.withdraw_approval("tunel-abcd", "r1");

    assert!(
        tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")).is_empty(),
        "a withdrawn request stayed in the mirror, and would come back on the next restart"
    );
}

/// One withdrawal answers for one question. A harness that ends a turn while
/// two are outstanding must not take the other with it, and neither must a
/// second resident's.
#[test]
fn withdrawing_one_request_leaves_the_others_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let cp = daemon_cp(tmp.path());
    let _link = tunel_cp::testing::collect(
        cp.clone(),
        std::os::unix::net::UnixListener::bind(tmp.path().join("cp.sock")).unwrap(),
    );
    tunel_cp::testing::on_approval_requested(&cp, "tunel-abcd".into(), request_fixture())
        .expect("recorded");
    let mut second = request_fixture();
    second.request_id = "r2".into();
    tunel_cp::testing::on_approval_requested(&cp, "tunel-abcd".into(), second).expect("recorded");
    let mut elsewhere = request_fixture();
    elsewhere.request_id = "r1".into();
    tunel_cp::testing::on_approval_requested(&cp, "tunel-efgh".into(), elsewhere)
        .expect("recorded");

    cp.withdraw_approval("tunel-abcd", "r1");

    assert_eq!(
        tunel_cp::testing::pending_on_disk(&tmp.path().join("registry.json")),
        [
            ("tunel-abcd".to_string(), "r2".to_string()),
            ("tunel-efgh".to_string(), "r1".to_string()),
        ],
        "withdrawing one question took another with it"
    );
}

/// A withdrawal for something nothing is holding is silent. Two arrivals of the
/// same withdrawal are one event, and a second resolved record would draw a
/// second folded card in the transcript for a question asked once.
#[test]
fn a_withdrawal_of_a_request_nobody_is_holding_writes_nothing() {
    let cp = test_cp();
    let _shim = cp.connect_shim("tunel-abcd");
    cp.on_approval_requested("tunel-abcd".into(), request_fixture())
        .expect("recorded");

    cp.withdraw_approval("tunel-abcd", "r1");
    cp.withdraw_approval("tunel-abcd", "r1");
    cp.withdraw_approval("tunel-abcd", "never-asked");

    assert_eq!(
        cp.records("approval_resolved").len(),
        1,
        "a withdrawal was recorded for a request that was not pending"
    );
}
