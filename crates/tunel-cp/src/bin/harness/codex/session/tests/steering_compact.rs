//! steering, attribution, and compact

use super::*;

#[test]
fn the_operators_words_are_never_steered_into_a_compaction() {
    // `steer_or_start` sends text into whatever `active_turn` holds, and a
    // compaction sets it. Injecting a sentence into a summarization is
    // behaviour nobody has measured and nobody wants.
    let s = test_session_with_active_turn("turn-1", TurnOwner::Compaction);
    s.steer_or_start("hello").expect("delivered");
    let sent = s.last_request();
    assert_eq!(
        sent.0, "turn/start",
        "the operator's words were steered into a compaction"
    );
    assert_eq!(sent.1["input"][0]["text"], "hello");
}

#[test]
fn an_operator_turn_starting_during_a_compaction_is_not_stolen_by_it() {
    // `turn/started` alone cannot tell the two kinds of turn apart — see
    // the doc comment on `Inner::active_turn` — so guessing "the next
    // turn to start is the one I asked for" would race an operator's own
    // turn arriving between the `compact` request and the compaction's
    // own `turn/started`. The correct behaviour is to default to
    // `Operator` regardless of a compaction being outstanding, and to
    // correct only once that specific turn's own item confirms it.
    let s = test_session_after_compact_requested();
    s.on_notification(
        "turn/started",
        json!({"threadId":"t-1", "turn": {"id": "t1"}}),
    );
    assert_eq!(s.turn_owner("t1"), Some(TurnOwner::Operator));
}

#[test]
fn a_compaction_turn_is_recognized_once_its_own_item_arrives() {
    let s = test_session_after_compact_requested();
    s.on_notification(
        "turn/started",
        json!({"threadId":"t-1", "turn": {"id": "c1"}}),
    );
    assert_eq!(
        s.turn_owner("c1"),
        Some(TurnOwner::Operator),
        "not yet confirmed"
    );
    s.on_notification("item/started", compaction_item_json("c1"));
    assert_eq!(s.turn_owner("c1"), Some(TurnOwner::Compaction));
}

#[test]
fn a_compaction_turn_is_not_reported_as_a_completed_turn() {
    // `TurnCompleted` becomes `last_seen_turn_id`, the bound a pick-up
    // will not re-import past. Whether a compaction turn appears in
    // *resumed* history is unmeasured; not reporting it is the side of
    // that unknown this contract prefers — a pick-up shows a visible
    // duplicate rather than silently dropping a whole conversation.
    //
    // The emit reads the notification's own turn id, not `active_turn` —
    // fixing only the ownership comparison would leave this arm reporting
    // a confirmed compaction anyway, which is why this test exists and
    // must be mutated to prove it: guard the `compacting` lookup away and
    // watch this fail.
    let s = test_session_after_compact_requested();
    s.on_notification(
        "turn/started",
        json!({"threadId":"t-1", "turn": {"id": "c1"}}),
    );
    s.on_notification("item/completed", compaction_item_json("c1"));
    s.drain_messages();
    s.on_notification(
        "turn/completed",
        json!({"threadId":"t-1", "turn": {"id": "c1"}}),
    );
    let sent = s.drain_messages();
    assert!(
        !sent
            .iter()
            .any(|m| matches!(m, ShimToCp::TurnCompleted { .. })),
        "{sent:?}"
    );
    assert!(
        sent.iter().any(|m| matches!(
            m,
            ShimToCp::CompactOutcome { nonce, ok: true, busy: false, .. }
                if nonce == "nonce-1"
        )),
        "{sent:?}"
    );
}

#[test]
fn an_operator_turn_is_still_reported_as_a_completed_turn() {
    // The narrowing above must not swallow the ordinary case.
    let s = test_session_with_active_turn("turn-1", TurnOwner::Operator);
    s.on_notification(
        "turn/completed",
        json!({"threadId":"t-1", "turn": {"id": "turn-1"}}),
    );
    let sent = s.drain_messages();
    assert!(
        sent.iter().any(|m| matches!(m,
            ShimToCp::TurnCompleted { turn_id, .. } if turn_id == "turn-1")),
        "{sent:?}"
    );
}

#[test]
fn a_compact_while_a_turn_is_running_answers_busy_without_asking_the_server() {
    let s = test_session_with_active_turn("turn-1", TurnOwner::Operator);
    let before = s.requests_sent().len();
    let out = s.compact("nonce-1");
    assert!(
        matches!(
            out,
            Some(ShimToCp::CompactOutcome {
                busy: true,
                ok: false,
                ..
            })
        ),
        "{out:?}"
    );
    assert_eq!(
        s.requests_sent().len(),
        before,
        "a busy compact asked the server something"
    );
}

#[test]
fn a_compact_with_no_turn_running_sends_the_request_and_answers_nothing_yet() {
    let s = a_session_with_no_running_turn("t-1");
    let out = s.compact("nonce-1");
    assert!(out.is_none(), "{out:?}");
    let sent = s.last_request();
    assert_eq!(sent.0, "thread/compact/start");
    assert_eq!(sent.1["threadId"], "t-1");
}

#[test]
fn a_compact_with_no_thread_yet_is_answered_immediately() {
    let s = a_session();
    let out = s.compact("nonce-1");
    assert!(
        matches!(
            out,
            Some(ShimToCp::CompactOutcome {
                busy: false,
                ok: false,
                ..
            })
        ),
        "{out:?}"
    );
}

#[test]
fn a_refused_compact_request_is_answered_rather_than_left_hanging() {
    // A refusal of `thread/compact/start` itself, not a failure inside the
    // turn it would have caused — there is no such turn. Without this the
    // nonce would sit unanswered until the phone's own deadline, which
    // reads as a dead resident rather than a plain refusal.
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    s.on_reply_error(-32600, "no such thread");
    let sent = s.drain_messages();
    assert!(
        sent.iter().any(|m| matches!(
            m,
            ShimToCp::CompactOutcome { nonce, ok: false, busy: false, .. }
                if nonce == "nonce-1"
        )),
        "{sent:?}"
    );
}

#[test]
fn an_error_notification_during_a_compaction_fails_it_without_a_turn_completing() {
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    s.on_notification(
        "turn/started",
        json!({"threadId":"t-1", "turn": {"id": "c1"}}),
    );
    s.on_notification("item/started", compaction_item_json("c1"));
    s.drain_messages();
    s.on_notification(
        "error",
        json!({"threadId":"t-1", "message": "not enough messages to compact"}),
    );
    let sent = s.drain_messages();
    assert!(
        sent.iter().any(|m| matches!(
            m,
            ShimToCp::CompactOutcome { nonce, ok: false, busy: false, detail: Some(d), .. }
                if nonce == "nonce-1" && d.contains("not enough messages")
        )),
        "{sent:?}"
    );
}

/// A compaction's `error` in the shape the 0.163.0 app-server's generated
/// schema gives `ErrorNotification`: the text under `error.message`, and
/// `turnId` and `willRetry` required.
fn compaction_error_0_163(will_retry: bool) -> Value {
    json!({
        "threadId": "t-1",
        "turnId": "c1",
        "willRetry": will_retry,
        "error": {
            "message": "not enough messages to compact",
            "codexErrorInfo": null,
            "additionalDetails": null,
        },
    })
}

fn a_compaction_in_flight() -> TestSession {
    let s = a_session_with_no_running_turn("t-1");
    assert!(s.compact("nonce-1").is_none());
    s.on_notification(
        "turn/started",
        json!({"threadId":"t-1", "turn": {"id": "c1"}}),
    );
    s.on_notification("item/started", compaction_item_json("c1"));
    s.drain_messages();
    s
}

#[test]
fn a_compaction_error_in_the_0_163_shape_reports_its_nested_message() {
    let s = a_compaction_in_flight();
    s.on_notification("error", compaction_error_0_163(false));
    let sent = s.drain_messages();
    assert!(
        sent.iter().any(|m| matches!(
            m,
            ShimToCp::CompactOutcome { nonce, ok: false, busy: false, detail: Some(d), .. }
                if nonce == "nonce-1" && d == "not enough messages to compact"
        )),
        "{sent:?}"
    );
}

#[test]
fn a_compaction_error_the_harness_will_retry_is_not_the_outcome() {
    // The harness is going to try again, so the compaction has not failed:
    // the request stays outstanding and the turn's own end answers it.
    let s = a_compaction_in_flight();
    s.on_notification("error", compaction_error_0_163(true));
    let sent = s.drain_messages();
    assert!(
        sent.iter()
            .all(|m| !matches!(m, ShimToCp::CompactOutcome { .. })),
        "{sent:?}"
    );
    assert!(
        sent.iter().any(|m| matches!(m, ShimToCp::Trace { .. })),
        "the retried error is still in the trace: {sent:?}"
    );
    s.on_notification(
        "turn/completed",
        json!({"threadId":"t-1", "turn": {"id": "c1", "status": "completed"}}),
    );
    let sent = s.drain_messages();
    assert!(
        sent.iter().any(|m| matches!(
            m,
            ShimToCp::CompactOutcome { nonce, ok: true, .. } if nonce == "nonce-1"
        )),
        "{sent:?}"
    );
}

#[test]
fn a_compaction_turn_that_ends_failed_or_interrupted_after_a_retry_is_a_failure() {
    // Retries ran out: the turn itself ends unsuccessfully, and its own
    // error is the detail.
    for status in ["failed", "interrupted"] {
        let s = a_compaction_in_flight();
        s.on_notification("error", compaction_error_0_163(true));
        s.drain_messages();
        s.on_notification(
            "turn/completed",
            json!({"threadId":"t-1", "turn": {
                "id": "c1", "status": status,
                "error": {"message": "stream disconnected before completion"},
            }}),
        );
        let sent = s.drain_messages();
        assert!(
            sent.iter().any(|m| matches!(
                m,
                ShimToCp::CompactOutcome { nonce, ok: false, busy: false, detail: Some(d), .. }
                    if nonce == "nonce-1" && d == "stream disconnected before completion"
            )),
            "{status}: {sent:?}"
        );
    }
}

#[test]
fn an_error_notification_with_no_compaction_outstanding_is_traced_as_before() {
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "error",
        json!({"threadId":"t-1","message": "the model provider refused"}),
    );
    let traced = s.drain_traces();
    assert_eq!(traced.len(), 1, "{traced:?}");
    assert_eq!(traced[0]["method"], "error");
    assert!(s
        .drain_messages()
        .iter()
        .all(|m| !matches!(m, ShimToCp::CompactOutcome { .. })));
}
