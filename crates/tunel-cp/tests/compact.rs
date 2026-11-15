//! Asking a resident to compact, and what comes back.
//!
//! Three properties this file exists to hold, each of which fails silently if
//! it is lost:
//!
//! * the instruction reaches the shim as its **own verb**, not as a message —
//!   `/compact` typed as chat works on one harness and is eight literal
//!   characters on the other;
//! * `busy` and `failed` stay different words, because they are different
//!   facts the operator acts on differently;
//! * a shim that answers **nothing** still produces an outcome, because a
//!   deploy does not restart a running resident and an older shim drops an
//!   unrecognised instruction at `debug`.

use proto::payload::CompactResult;
use tunel_cp::adapter::{CpToShim, ShimToCp};
use tunel_cp::daemon::COMPACT_OUTCOME_DEADLINE;
use tunel_cp::testing::{next_to_shim, CpBuilder};

/// A `compact` frame as the boundary forwards one: signed upstream, so the body
/// here is what `tunneld` has already verified.
///
/// Stamped with the clock, as the app stamps every command it signs: a payload
/// that says nothing about when it was signed is refused as stale by both
/// daemons, so an unstamped one never reaches this end at all.
fn inbound_compact(model_id: &str, nonce: &str) -> proto::link::TunToCp {
    let payload = serde_json::json!({
        "action": "compact", "model_id": model_id, "nonce": nonce,
        "issued_at": proto::frame::now_ms(),
    })
    .to_string();
    proto::link::TunToCp::Inbound {
        device_id: "device-1".into(),
        frame: proto::frame::Frame {
            v: proto::frame::PROTO_V,
            channel: "control".into(),
            model_id: Some(model_id.to_string()),
            seq: 0,
            ts: proto::frame::now_ms(),
            kind: "compact".into(),
            content_type: "application/json".into(),
            body: Some(serde_json::json!({ "payload": payload, "sig": "x" })),
            blob_ref: None,
            part: None,
            parts: None,
        },
    }
}

#[test]
fn a_compact_reaches_the_resident_as_its_own_verb_and_not_as_a_message() {
    // The property the whole design turns on. Delivered as chat, `/compact`
    // would work on one harness and arrive as eight literal characters on the
    // other — so it is its own verb, and this is what says so.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let shim = cp.connect_shim(&id);
    cp.deliver(inbound_compact(&id, "n1")).unwrap();
    match next_to_shim(&shim) {
        CpToShim::Compact { nonce } => assert_eq!(nonce, "n1"),
        other => panic!("a compact reached the shim as {other:?}"),
    }
}

#[test]
fn a_compact_for_a_resident_with_no_shim_is_acked_failed_rather_than_left_pending() {
    // No connection to write to, so nothing will ever answer. The operator gets
    // a definite outcome now rather than a three-minute wait for `Unanswered`.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    cp.deliver(inbound_compact(&id, "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    let ack = cp
        .last_compact_ack()
        .expect("an undeliverable compact is acked");
    assert_eq!(ack.result, CompactResult::Failed);
    assert_eq!(
        ack.detail.as_deref(),
        Some("Session not connected. Try again."),
        "a failure with nothing useful to say about itself"
    );
    cp.expire_pending_compacts(COMPACT_OUTCOME_DEADLINE + std::time::Duration::from_secs(1));
    assert_eq!(
        cp.last_compact_ack()
            .expect("the immediate failure remains the last outcome")
            .result,
        CompactResult::Failed,
        "an undeliverable compact is removed from the pending set"
    );
}

#[test]
fn a_shim_that_never_answers_is_acked_unanswered_rather_than_left_silent() {
    // The case this deadline exists for. A deploy does not restart a running
    // resident, and a shim older than this instruction drops it at `debug` and
    // answers nothing at all — so silence has to become an outcome somewhere.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver(inbound_compact(&id, "n1")).unwrap();
    // The instruction is delivered on a worker thread; it must have landed
    // before its stamp is rewound.
    assert!(cp.wait_for_inbound_workers());
    cp.expire_pending_compacts(COMPACT_OUTCOME_DEADLINE + std::time::Duration::from_secs(1));
    let ack = cp
        .last_compact_ack()
        .expect("an unanswered compact is acked");
    assert_eq!(ack.result, CompactResult::Unanswered);
    assert_eq!(ack.nonce, "n1");
}

#[test]
fn a_busy_outcome_acks_busy_and_never_failed() {
    // Different sentences on the phone. A session that is merely working must
    // not read as one whose compaction failed.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver(inbound_compact(&id, "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    cp.deliver_shim_message(ShimToCp::CompactOutcome {
        model_id: id.clone(),
        nonce: "n1".into(),
        ok: false,
        busy: true,
        detail: None,
    })
    .unwrap();
    let ack = cp.last_compact_ack().expect("an outcome is acked");
    assert_eq!(ack.result, CompactResult::Busy);
}

#[test]
fn the_harness_s_own_sentence_survives_to_the_ack() {
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver(inbound_compact(&id, "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    cp.deliver_shim_message(ShimToCp::CompactOutcome {
        model_id: id.clone(),
        nonce: "n1".into(),
        ok: false,
        busy: false,
        detail: Some("Not enough messages to compact.".into()),
    })
    .unwrap();
    let ack = cp.last_compact_ack().expect("an outcome is acked");
    assert_eq!(ack.result, CompactResult::Failed);
    assert_eq!(
        ack.detail.as_deref(),
        Some("Not enough messages to compact.")
    );
}

#[test]
fn a_successful_compaction_acks_compacted() {
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver(inbound_compact(&id, "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    cp.deliver_shim_message(ShimToCp::CompactOutcome {
        model_id: id.clone(),
        nonce: "n1".into(),
        ok: true,
        busy: false,
        detail: None,
    })
    .unwrap();
    assert_eq!(
        cp.last_compact_ack().expect("an outcome is acked").result,
        CompactResult::Compacted
    );
}

#[test]
fn an_outcome_quoting_an_unknown_nonce_acks_nothing() {
    // Either a duplicate of one already answered, or an answer to a compact
    // this daemon never sent. A second ack would land on the phone as a fresh
    // outcome for a sheet the operator has already closed.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver_shim_message(ShimToCp::CompactOutcome {
        model_id: id.clone(),
        nonce: "never-sent".into(),
        ok: true,
        busy: false,
        detail: None,
    })
    .unwrap();
    assert!(cp.last_compact_ack().is_none());
}

#[test]
fn an_answered_compact_is_not_acked_a_second_time_by_the_deadline() {
    // The pending entry is removed when the outcome lands, so the sweep that
    // runs minutes later finds nothing. Without that, every compaction would be
    // acked twice: once correctly, then again as `Unanswered`.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver(inbound_compact(&id, "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    cp.deliver_shim_message(ShimToCp::CompactOutcome {
        model_id: id.clone(),
        nonce: "n1".into(),
        ok: true,
        busy: false,
        detail: None,
    })
    .unwrap();
    cp.expire_pending_compacts(COMPACT_OUTCOME_DEADLINE + std::time::Duration::from_secs(1));
    assert_eq!(
        cp.last_compact_ack().expect("an outcome is acked").result,
        CompactResult::Compacted,
        "the deadline acked a compact that had already been answered"
    );
}
