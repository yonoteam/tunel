//! Compaction uses a distinct shim command: chat text `/compact` invokes Claude compaction but
//! remains literal text in Codex. Keep `Busy` distinct from `Failed`, and return `Unanswered`
//! when a shim sends no outcome. Deploys leave running residents on their existing shim, which
//! may not support the command.

use proto::payload::CompactResult;
use tunel_cp::adapter::{CpToShim, ShimToCp};
use tunel_cp::daemon::COMPACT_OUTCOME_DEADLINE;
use tunel_cp::testing::{next_to_shim, CpBuilder};

/// The boundary verifies signatures before forwarding. Use the current `issued_at` because
/// both daemons refuse an unstamped signed command as stale.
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
    // Without a shim connection, failure is known immediately and should not wait for
    // `COMPACT_OUTCOME_DEADLINE`.
    for closed_socket in [false, true] {
        let cp = CpBuilder::new_temp_collecting();
        let id = cp.register_running("tunel-aaaa");
        if closed_socket {
            let shim = cp.connect_shim(&id);
            drop(shim);
        }
        cp.deliver(inbound_compact(&id, "n1")).unwrap();
        assert!(cp.wait_for_inbound_workers());
        let ack = cp
            .last_compact_ack()
            .expect("an undeliverable compact is acked");
        assert_eq!(ack.result, CompactResult::Failed);
        assert_eq!(
            ack.detail.as_deref(),
            tunel_cp::testing::phone_sentences()["compact_delivery_failure"].as_str(),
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
}

#[test]
fn a_shim_that_never_answers_is_acked_unanswered_rather_than_left_silent() {
    // A deploy leaves running residents on their existing shim. An older shim can drop an
    // unsupported instruction at debug level without answering.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver(inbound_compact(&id, "n1")).unwrap();
    // Wait for the worker to insert the pending command before rewinding its timestamp.
    assert!(cp.wait_for_inbound_workers());
    cp.expire_pending_compacts(COMPACT_OUTCOME_DEADLINE + std::time::Duration::from_secs(1));
    let ack = cp
        .last_compact_ack()
        .expect("an unanswered compact is acked");
    assert_eq!(ack.result, CompactResult::Unanswered);
    assert_eq!(ack.nonce, "n1");
}

#[test]
fn a_compaction_that_outlasts_the_deadline_still_reaches_the_phone_once() {
    // A compaction can run past the deadline. The phone keeps the button on
    // Compacting… after `Unanswered`, so the harness's late outcome must still
    // be acked, and only once.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver(inbound_compact(&id, "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    cp.expire_pending_compacts(COMPACT_OUTCOME_DEADLINE + std::time::Duration::from_secs(1));
    assert_eq!(
        cp.last_compact_ack().expect("unanswered").result,
        CompactResult::Unanswered
    );
    let late = |busy: bool| ShimToCp::CompactOutcome {
        model_id: id.clone(),
        nonce: "n1".into(),
        ok: !busy,
        busy,
        detail: None,
    };
    cp.deliver_shim_message(late(false)).unwrap();
    let ack = cp.last_compact_ack().expect("the late outcome is acked");
    assert_eq!(
        (ack.nonce.as_str(), ack.result),
        ("n1", CompactResult::Compacted)
    );
    cp.deliver_shim_message(late(true)).unwrap();
    assert_eq!(
        cp.last_compact_ack()
            .expect("still the late outcome")
            .result,
        CompactResult::Compacted,
        "a second outcome for the same compaction is not acked again"
    );
}

#[test]
fn a_new_compaction_replaces_the_late_one_it_follows() {
    // At most one late compaction is remembered per resident.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let _shim = cp.connect_shim(&id);
    cp.deliver(inbound_compact(&id, "n1")).unwrap();
    assert!(cp.wait_for_inbound_workers());
    cp.expire_pending_compacts(COMPACT_OUTCOME_DEADLINE + std::time::Duration::from_secs(1));
    cp.deliver(inbound_compact(&id, "n2")).unwrap();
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
        cp.last_compact_ack().expect("the unanswered ack").result,
        CompactResult::Unanswered,
        "an outcome for the replaced compaction is not acked"
    );
}

#[test]
fn a_busy_outcome_acks_busy_and_never_failed() {
    // The phone presents `Busy` as a retryable state rather than a failed compaction.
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
    // An unknown nonce can belong to a duplicate outcome or a command this daemon never sent.
    // A second acknowledgement would display a new outcome after the operator closed the
    // sheet.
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
    // Remove the pending entry when the outcome arrives, or the deadline sends a second
    // acknowledgement as `Unanswered`.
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
