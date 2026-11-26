//! Steering, turn ownership, and compaction.

use super::*;

#[test]
fn the_operators_words_are_never_steered_into_a_compaction() {
    // The method `steer_or_start` steers text into the turn in `active_turn`, and a
    // compaction sets that field. Steering operator text into a
    // summarization has never been measured and is not wanted.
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
    // A `turn/started` notification does not say which kind of turn it
    // starts (see the doc comment on `Inner::active_turn`). Guessing "the next
    // turn to start is the one I asked for" would misattribute an operator
    // turn that starts between the `compact` request and the compaction's
    // `turn/started`. The owner is therefore `Operator` even while a
    // compaction is outstanding, and changes to `Compaction` only when that
    // turn's own `contextCompaction` item arrives.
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
    // The message `TurnCompleted` sets `last_seen_turn_id`, the turn a pick-up does not
    // re-import past. Whether a compaction turn appears in resumed history
    // has not been measured. Not reporting it means a wrong guess shows a
    // duplicate after a pick-up, where reporting it could make a pick-up
    // skip a whole conversation.
    //
    // The `turn/completed` arm reads the notification's own turn id, not
    // `active_turn`, so correcting only the ownership comparison would
    // still report a confirmed compaction. Removing the `compacting` lookup
    // makes this test fail.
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
    // Excluding compaction turns must not suppress an operator turn's
    // `TurnCompleted`.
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
    // This is an error reply to `thread/compact/start` itself, so no
    // compaction turn exists to report a failure. Without an outcome here the
    // nonce stays unanswered until the phone's deadline, which the phone
    // shows as an unresponsive resident rather than a refusal.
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
    // With `willRetry` true the compaction has not failed. The request
    // stays outstanding until the turn's `turn/completed` answers it.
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
    // After the retries are exhausted the turn ends unsuccessfully, and the
    // outcome's detail is the turn's own error message.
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
