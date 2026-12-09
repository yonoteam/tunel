use std::time::Duration;
use tunel_cp::message_journal::{
    MessageDirection, MessageDraft, MessageJournal, MessageJournalLimits, MessageOutcome,
    NativeMessageContext, OutcomeReconciliation, OutcomeTransitionResult, MESSAGE_OUTCOME_DEADLINE,
    PROJECTION_RECEIPT_VERSION,
};
use tunel_cp::testing::open_message_journal_with_limits;

fn draft(exchange_id: &str, text: &str) -> MessageDraft {
    MessageDraft {
        exchange_id: exchange_id.into(),
        sender_id: "coordinator".into(),
        sender_name: "Coordinator".into(),
        recipient_id: "resident".into(),
        recipient_name: "Resident".into(),
        direction: MessageDirection::CoordinatorToResident,
        created_at_ms: 1_000,
        text: text.into(),
        native_context: None,
    }
}

#[test]
fn pending_message_is_durable_before_its_dispatch_identity_returns() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let saved = journal
        .append_pending(draft("exchange-opaque-1", "send this once"))
        .unwrap();

    assert_eq!(saved.outcome, MessageOutcome::Pending);
    assert_eq!(saved.text, "send this once");
    assert_ne!(saved.message_id, saved.exchange_id);
    drop(journal);

    let journal = MessageJournal::open(&store_dir).unwrap();
    assert_eq!(journal.get(&saved.message_id).unwrap(), Some(saved));
}

#[test]
fn every_send_gets_a_globally_distinct_message_id_separate_from_exchange_id() {
    let temp = tempfile::tempdir().unwrap();
    let mut journal = MessageJournal::open(&temp.path().join("store")).unwrap();
    let first = journal
        .append_pending(draft("exchange-opaque-2", "first"))
        .unwrap();
    let second = journal
        .append_pending(draft("exchange-opaque-2", "second"))
        .unwrap();

    assert_ne!(first.message_id, second.message_id);
    assert_ne!(first.message_id, first.exchange_id);
    assert_ne!(second.message_id, second.exchange_id);
}

#[test]
fn outcome_graph_rejects_skips_but_allows_direct_correlated_refusal() {
    let temp = tempfile::tempdir().unwrap();
    let mut journal = MessageJournal::open(&temp.path().join("store")).unwrap();
    let message = journal
        .append_pending(draft("exchange-opaque-3", "try input"))
        .unwrap();

    assert!(journal
        .transition_outcome(&message.message_id, MessageOutcome::HarnessAccepted, 1_001)
        .is_err());
    assert_eq!(
        journal
            .transition_outcome(&message.message_id, MessageOutcome::Refused, 1_002)
            .unwrap(),
        OutcomeTransitionResult::Applied
    );
    assert_eq!(
        journal.get(&message.message_id).unwrap().unwrap().outcome,
        MessageOutcome::Refused
    );
}

#[test]
fn unknown_is_durable_and_late_harness_success_cannot_rewrite_it() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let message = journal
        .append_pending(draft("exchange-opaque-4", "possibly delivered"))
        .unwrap();
    journal.mark_dispatch_started(&message.message_id).unwrap();
    journal
        .transition_outcome(
            &message.message_id,
            MessageOutcome::TransportAccepted,
            1_010,
        )
        .unwrap();
    journal
        .transition_outcome(&message.message_id, MessageOutcome::Unknown, 1_020)
        .unwrap();
    assert_eq!(
        journal
            .transition_outcome(&message.message_id, MessageOutcome::HarnessAccepted, 1_030,)
            .unwrap(),
        OutcomeTransitionResult::LateIgnored
    );
    drop(journal);

    let journal = MessageJournal::open(&store_dir).unwrap();
    let restored = journal.get(&message.message_id).unwrap().unwrap();
    assert_eq!(restored.outcome, MessageOutcome::Unknown);
    assert_eq!(
        restored
            .outcome_history
            .iter()
            .map(|transition| transition.outcome)
            .collect::<Vec<_>>(),
        vec![
            MessageOutcome::Pending,
            MessageOutcome::TransportAccepted,
            MessageOutcome::Unknown
        ]
    );
}

#[test]
fn delivered_is_reachable_only_from_transport_accepted() {
    let temp = tempfile::tempdir().unwrap();
    let mut journal = MessageJournal::open(&temp.path().join("store")).unwrap();
    let message = journal
        .append_pending(draft("exchange-delivered-1", "written to a harness"))
        .unwrap();

    assert!(
        journal
            .transition_outcome(&message.message_id, MessageOutcome::Delivered, 1_001)
            .is_err(),
        "a message never written cannot have been delivered"
    );
    journal.mark_dispatch_started(&message.message_id).unwrap();
    journal
        .transition_outcome(
            &message.message_id,
            MessageOutcome::TransportAccepted,
            1_002,
        )
        .unwrap();
    assert_eq!(
        journal
            .transition_outcome(&message.message_id, MessageOutcome::Delivered, 1_003)
            .unwrap(),
        OutcomeTransitionResult::Applied
    );
    assert_eq!(
        journal.get(&message.message_id).unwrap().unwrap().outcome,
        MessageOutcome::Delivered
    );
}

#[test]
fn delivered_is_terminal_durable_and_survives_recovery() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let message = journal
        .append_pending(draft("exchange-delivered-2", "written to a harness"))
        .unwrap();
    journal.mark_dispatch_started(&message.message_id).unwrap();
    journal
        .transition_outcome(
            &message.message_id,
            MessageOutcome::TransportAccepted,
            1_010,
        )
        .unwrap();
    journal
        .transition_outcome(&message.message_id, MessageOutcome::Delivered, 1_020)
        .unwrap();
    for late in [
        MessageOutcome::HarnessAccepted,
        MessageOutcome::Refused,
        MessageOutcome::Unknown,
    ] {
        assert_eq!(
            journal
                .transition_outcome(&message.message_id, late, 1_030)
                .unwrap(),
            OutcomeTransitionResult::LateIgnored,
            "{late:?} rewrote a delivered message"
        );
    }
    drop(journal);

    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let far_past_deadline = 1_000 + MESSAGE_OUTCOME_DEADLINE.as_millis() as u64 * 10;
    assert!(
        journal
            .reconciliation_work(far_past_deadline)
            .unwrap()
            .is_empty(),
        "a delivered message is settled, not awaiting reconciliation"
    );
    let restored = journal.get(&message.message_id).unwrap().unwrap();
    assert_eq!(restored.outcome, MessageOutcome::Delivered);
    assert_eq!(
        restored
            .outcome_history
            .iter()
            .map(|transition| transition.outcome)
            .collect::<Vec<_>>(),
        vec![
            MessageOutcome::Pending,
            MessageOutcome::TransportAccepted,
            MessageOutcome::Delivered
        ]
    );
    assert_eq!(
        serde_json::to_value(MessageOutcome::Delivered).unwrap(),
        "delivered"
    );
}

#[test]
fn outcome_deadline_is_strictly_below_relay_timeout_with_ten_seconds_margin() {
    assert!(MESSAGE_OUTCOME_DEADLINE < tunel_cp::mcp::RELAY_TIMEOUT);
    assert_eq!(
        tunel_cp::mcp::RELAY_TIMEOUT - MESSAGE_OUTCOME_DEADLINE,
        Duration::from_secs(10)
    );
}

#[test]
fn oversized_journal_is_rejected_from_metadata_before_json_decode() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let path = MessageJournal::path_under_store(&store_dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"not-json-but-deliberately-too-large").unwrap();
    let error = open_message_journal_with_limits(
        &store_dir,
        MessageJournalLimits {
            max_bytes: 8,
            max_records: 4,
            max_tombstones: 4,
        },
    )
    .err()
    .expect("oversized file must be rejected");
    assert!(error.to_string().contains("byte limit"));
    assert!(!format!("{error:#}").contains("decode coordinator message journal"));
}

#[test]
fn message_record_admission_reserves_every_outcome_and_projection_receipt() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("measure");
    let mut measurement = MessageJournal::open(&store_dir).unwrap();
    let message = measurement
        .append_pending(draft("exchange-reserve", "reserve the full path"))
        .unwrap();
    let reservation_bytes = measurement.reserved_capacity_bytes_for_test();
    drop(measurement);

    let exact_dir = temp.path().join("exact");
    let exact_limits = MessageJournalLimits {
        max_bytes: reservation_bytes,
        max_records: 1,
        max_tombstones: 1,
    };
    let mut journal = open_message_journal_with_limits(&exact_dir, exact_limits).unwrap();
    let admitted = journal
        .append_pending(draft("exchange-reserve", "reserve the full path"))
        .expect("admission reserves the complete later serialization");
    assert_eq!(admitted.message_id.len(), message.message_id.len());
    journal.mark_dispatch_started(&admitted.message_id).unwrap();
    journal
        .transition_outcome(
            &admitted.message_id,
            MessageOutcome::TransportAccepted,
            1_001,
        )
        .unwrap();
    journal
        .transition_outcome(&admitted.message_id, MessageOutcome::HarnessAccepted, 1_002)
        .unwrap();
    for participant in ["coordinator", "resident"] {
        for stage in [
            MessageOutcome::Pending,
            MessageOutcome::TransportAccepted,
            MessageOutcome::HarnessAccepted,
        ] {
            journal
                .record_projection_receipt(
                    &admitted.message_id,
                    participant,
                    stage,
                    PROJECTION_RECEIPT_VERSION,
                )
                .unwrap();
        }
    }
    let bytes = std::fs::metadata(MessageJournal::path_under_store(&exact_dir))
        .unwrap()
        .len() as usize;
    assert!(bytes <= reservation_bytes);

    let too_small_dir = temp.path().join("one-byte-short");
    let too_small = MessageJournalLimits {
        max_bytes: reservation_bytes - 1,
        ..exact_limits
    };
    let mut journal = open_message_journal_with_limits(&too_small_dir, too_small).unwrap();
    assert!(journal
        .append_pending(draft("exchange-reserve", "reserve the full path"))
        .unwrap_err()
        .to_string()
        .contains("capacity"));
}

#[test]
fn message_count_and_tombstone_limits_apply_on_replacement_writes() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let limits = MessageJournalLimits {
        max_bytes: 1024 * 1024,
        max_records: 1,
        max_tombstones: 1,
    };
    let mut journal = open_message_journal_with_limits(&store_dir, limits).unwrap();
    journal
        .append_pending(draft("exchange-count-1", "first"))
        .unwrap();
    let before = std::fs::read(MessageJournal::path_under_store(&store_dir)).unwrap();
    assert!(journal
        .append_pending(draft("exchange-count-2", "second"))
        .is_err());
    assert_eq!(
        std::fs::read(MessageJournal::path_under_store(&store_dir)).unwrap(),
        before
    );
    journal.retire_participant("one", 2_000).unwrap();
    assert!(journal.retire_participant("two", 2_001).is_err());
}

#[test]
fn recovery_returns_only_unresolved_reconciliation_work_without_resending() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let pending = journal
        .append_pending(draft("exchange-opaque-5", "pending text"))
        .unwrap();
    let transport = journal
        .append_pending(draft("exchange-opaque-6", "transport text"))
        .unwrap();
    journal
        .mark_dispatch_started(&transport.message_id)
        .unwrap();
    journal
        .transition_outcome(
            &transport.message_id,
            MessageOutcome::TransportAccepted,
            2_000,
        )
        .unwrap();
    drop(journal);

    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let first = journal.reconciliation_work(5_000).unwrap();
    let second = journal.reconciliation_work(5_000).unwrap();
    assert_eq!(first, second);
    assert_eq!(
        first,
        vec![
            OutcomeReconciliation {
                message_id: pending.message_id.clone(),
                exchange_id: pending.exchange_id.clone(),
                outcome: MessageOutcome::Pending,
                created_at_ms: 1_000,
            },
            OutcomeReconciliation {
                message_id: transport.message_id.clone(),
                exchange_id: transport.exchange_id.clone(),
                outcome: MessageOutcome::TransportAccepted,
                created_at_ms: 1_000,
            },
        ]
    );
    assert_eq!(
        journal.get(&pending.message_id).unwrap().unwrap().outcome,
        MessageOutcome::Pending
    );
    assert_eq!(
        journal.get(&transport.message_id).unwrap().unwrap().outcome,
        MessageOutcome::TransportAccepted
    );
}

#[test]
fn outcome_deadline_expires_at_twenty_seconds_not_before() {
    let temp = tempfile::tempdir().unwrap();
    let mut journal = MessageJournal::open(&temp.path().join("store")).unwrap();
    let message = journal
        .append_pending(draft("exchange-opaque-7", "deadline text"))
        .unwrap();
    journal.mark_dispatch_started(&message.message_id).unwrap();

    let before = journal.reconciliation_work(20_999).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].message_id, message.message_id);
    assert_eq!(before[0].outcome, MessageOutcome::Pending);
    assert!(journal.reconciliation_work(21_000).unwrap().is_empty());
    assert_eq!(
        journal.get(&message.message_id).unwrap().unwrap().outcome,
        MessageOutcome::Unknown
    );
}

#[test]
fn projection_receipt_recovers_the_missing_participant_after_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let message = journal
        .append_pending(draft("exchange-opaque-8", "project this text"))
        .unwrap();
    let pending = journal.projection_work().unwrap();
    assert_eq!(pending.len(), 2);
    let sender = pending
        .iter()
        .find(|projection| projection.participant_id == "coordinator")
        .unwrap();
    assert_eq!(sender.stage, MessageOutcome::Pending);
    assert_eq!(sender.exchange_id, message.exchange_id);
    assert_eq!(sender.message_id, message.message_id);
    assert_eq!(sender.text, "project this text");
    assert!(journal
        .record_projection_receipt(
            &message.message_id,
            "coordinator",
            MessageOutcome::HarnessAccepted,
            PROJECTION_RECEIPT_VERSION,
        )
        .is_err());
    assert!(journal
        .record_projection_receipt(
            &message.message_id,
            "coordinator",
            MessageOutcome::Pending,
            PROJECTION_RECEIPT_VERSION,
        )
        .unwrap());
    drop(journal);

    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let recovered = journal.projection_work().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].participant_id, "resident");
    assert_eq!(recovered[0].stage, MessageOutcome::Pending);
    assert_eq!(recovered[0].exchange_id, sender.exchange_id);
    assert_eq!(recovered[0].message_id, sender.message_id);
    assert_eq!(recovered[0].text, sender.text);
    assert_ne!(
        recovered[0].projection_id, sender.projection_id,
        "projection ids are participant-scoped"
    );
    assert!(journal
        .record_projection_receipt(
            &message.message_id,
            "resident",
            MessageOutcome::Pending,
            PROJECTION_RECEIPT_VERSION + 1,
        )
        .is_err());
    assert!(journal
        .record_projection_receipt(
            &message.message_id,
            "resident",
            MessageOutcome::Pending,
            PROJECTION_RECEIPT_VERSION,
        )
        .unwrap());
    assert!(!journal
        .record_projection_receipt(
            &message.message_id,
            "resident",
            MessageOutcome::Pending,
            PROJECTION_RECEIPT_VERSION,
        )
        .unwrap());
    assert!(journal.projection_work().unwrap().is_empty());
}

#[test]
fn version_one_journal_migrates_to_secret_scoped_projection_receipts() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let message = journal
        .append_pending(draft("exchange-legacy-projection", "preserve this message"))
        .unwrap();
    journal
        .record_projection_receipt(
            &message.message_id,
            "coordinator",
            MessageOutcome::Pending,
            PROJECTION_RECEIPT_VERSION,
        )
        .unwrap();
    drop(journal);

    let path = MessageJournal::path_under_store(&store_dir);
    let mut legacy: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    legacy["version"] = serde_json::json!(1);
    legacy["messages"][0]
        .as_object_mut()
        .unwrap()
        .remove("projection_secret");
    std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();

    let journal = MessageJournal::open(&store_dir).unwrap();
    let migrated = journal.get(&message.message_id).unwrap().unwrap();
    assert_eq!(migrated.text, "preserve this message");
    assert!(migrated.projection_receipts.is_empty());
    assert_eq!(journal.projection_work().unwrap().len(), 2);
    drop(journal);
    let migrated: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(migrated["version"], 2);
    assert_eq!(
        migrated["messages"][0]["projection_secret"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
}

#[test]
fn every_outcome_transition_gets_two_new_projection_stages() {
    let temp = tempfile::tempdir().unwrap();
    let mut journal = MessageJournal::open(&temp.path().join("store")).unwrap();
    let message = journal
        .append_pending(draft("exchange-opaque-9", "stage this"))
        .unwrap();
    let pending = journal.projection_work().unwrap();
    assert_eq!(pending.len(), 2);
    for participant in ["coordinator", "resident"] {
        journal
            .record_projection_receipt(
                &message.message_id,
                participant,
                MessageOutcome::Pending,
                PROJECTION_RECEIPT_VERSION,
            )
            .unwrap();
    }
    journal.mark_dispatch_started(&message.message_id).unwrap();
    journal
        .transition_outcome(
            &message.message_id,
            MessageOutcome::TransportAccepted,
            1_100,
        )
        .unwrap();

    let work = journal.projection_work().unwrap();
    assert_eq!(work.len(), 2);
    assert!(work
        .iter()
        .all(|projection| projection.stage == MessageOutcome::TransportAccepted));
    assert_ne!(work[0].projection_id, work[1].projection_id);
    assert!(work.iter().all(|projection| pending
        .iter()
        .all(|prior| prior.projection_id != projection.projection_id)));
}

#[test]
fn native_message_context_persists_exact_virtual_resident_and_run_generation() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut message = draft("exchange-opaque-10", "native input");
    message.recipient_id = "native-virtual-id".into();
    message.native_context = Some(NativeMessageContext {
        virtual_resident_id: "native-virtual-id".into(),
        execution_owner_id: "owner-id".into(),
        owner_epoch: "owner-epoch-6".into(),
        run_generation: "run-generation-7".into(),
    });
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let saved = journal.append_pending(message).unwrap();
    drop(journal);

    let journal = MessageJournal::open(&store_dir).unwrap();
    assert_eq!(
        journal
            .get(&saved.message_id)
            .unwrap()
            .unwrap()
            .native_context,
        Some(NativeMessageContext {
            virtual_resident_id: "native-virtual-id".into(),
            execution_owner_id: "owner-id".into(),
            owner_epoch: "owner-epoch-6".into(),
            run_generation: "run-generation-7".into(),
        })
    );
}

#[test]
fn native_message_context_cannot_be_bound_to_a_nonparticipant() {
    let temp = tempfile::tempdir().unwrap();
    let mut message = draft("exchange-opaque-11", "wrong native target");
    message.native_context = Some(NativeMessageContext {
        virtual_resident_id: "unrelated-native-id".into(),
        execution_owner_id: "owner-id".into(),
        owner_epoch: "owner-epoch-6".into(),
        run_generation: "run-generation-7".into(),
    });
    let mut journal = MessageJournal::open(&temp.path().join("store")).unwrap();

    assert!(journal.append_pending(message).is_err());
}

#[test]
fn malformed_or_ambiguous_message_history_fails_closed_on_load() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    journal
        .append_pending(draft("exchange-opaque-12", "durable message"))
        .unwrap();
    drop(journal);
    let path = MessageJournal::path_under_store(&store_dir);
    let valid_file = std::fs::read(&path).unwrap();

    let mut unknown = serde_json::from_slice::<serde_json::Value>(&valid_file).unwrap();
    unknown["unexpected"] = serde_json::Value::Bool(true);
    std::fs::write(&path, serde_json::to_vec(&unknown).unwrap()).unwrap();
    assert!(MessageJournal::open(&store_dir).is_err());

    let mut impossible = serde_json::from_slice::<serde_json::Value>(&valid_file).unwrap();
    impossible["messages"][0]["outcome"] = serde_json::json!("harness-accepted");
    impossible["messages"][0]["outcome_history"] = serde_json::json!([
        { "outcome": "pending", "at_ms": 1_000 },
        { "outcome": "harness-accepted", "at_ms": 1_001 }
    ]);
    std::fs::write(&path, serde_json::to_vec(&impossible).unwrap()).unwrap();
    assert!(MessageJournal::open(&store_dir).is_err());

    let mut duplicate = serde_json::from_slice::<serde_json::Value>(&valid_file).unwrap();
    let first = duplicate["messages"][0].clone();
    duplicate["messages"].as_array_mut().unwrap().push(first);
    std::fs::write(&path, serde_json::to_vec(&duplicate).unwrap()).unwrap();
    assert!(MessageJournal::open(&store_dir).is_err());
}

#[test]
fn retiring_a_participant_unknowns_open_messages_and_blocks_its_late_ack() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let message = journal
        .append_pending(draft("exchange-opaque-13", "retire safely"))
        .unwrap();
    for participant in ["coordinator", "resident"] {
        journal
            .record_projection_receipt(
                &message.message_id,
                participant,
                MessageOutcome::Pending,
                PROJECTION_RECEIPT_VERSION,
            )
            .unwrap();
    }

    assert_eq!(
        journal.retire_participant("resident", 2_000).unwrap(),
        vec![message.message_id.clone()]
    );
    assert_eq!(
        journal.get(&message.message_id).unwrap().unwrap().outcome,
        MessageOutcome::Unknown
    );
    let work = journal.projection_work().unwrap();
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].participant_id, "coordinator");
    assert_eq!(work[0].stage, MessageOutcome::Unknown);
    journal
        .record_projection_receipt(
            &message.message_id,
            "coordinator",
            MessageOutcome::Unknown,
            PROJECTION_RECEIPT_VERSION,
        )
        .unwrap();
    assert!(journal.projection_work().unwrap().is_empty());
    assert_eq!(
        journal
            .transition_outcome(&message.message_id, MessageOutcome::HarnessAccepted, 2_001,)
            .unwrap(),
        OutcomeTransitionResult::LateIgnored
    );
    assert!(journal
        .append_pending(draft("exchange-opaque-14", "must not return"))
        .is_err());
    drop(journal);

    let journal = MessageJournal::open(&store_dir).unwrap();
    assert_eq!(
        journal.get(&message.message_id).unwrap().unwrap().outcome,
        MessageOutcome::Unknown
    );
    assert!(journal.projection_work().unwrap().is_empty());
}

#[test]
fn harness_acknowledgements_obey_deadline_without_prior_reconciliation() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let before = journal
        .append_pending(draft("exchange-deadline-before", "before"))
        .unwrap();
    let exact = journal
        .append_pending(draft("exchange-deadline-exact", "exact"))
        .unwrap();
    let after = journal
        .append_pending(draft("exchange-deadline-after", "after"))
        .unwrap();
    for message in [&before, &exact, &after] {
        journal.mark_dispatch_started(&message.message_id).unwrap();
        journal
            .transition_outcome(
                &message.message_id,
                MessageOutcome::TransportAccepted,
                1_010,
            )
            .unwrap();
    }

    assert_eq!(
        journal
            .transition_outcome(&before.message_id, MessageOutcome::HarnessAccepted, 20_999)
            .unwrap(),
        OutcomeTransitionResult::Applied
    );
    assert_eq!(
        journal
            .transition_outcome(&exact.message_id, MessageOutcome::HarnessAccepted, 21_000)
            .unwrap(),
        OutcomeTransitionResult::LateIgnored
    );
    assert_eq!(
        journal
            .transition_outcome(&after.message_id, MessageOutcome::HarnessAccepted, 21_001)
            .unwrap(),
        OutcomeTransitionResult::LateIgnored
    );
    drop(journal);

    let journal = MessageJournal::open(&store_dir).unwrap();
    assert_eq!(
        journal.get(&before.message_id).unwrap().unwrap().outcome,
        MessageOutcome::HarnessAccepted
    );
    assert_eq!(
        journal.get(&exact.message_id).unwrap().unwrap().outcome,
        MessageOutcome::Unknown
    );
    assert_eq!(
        journal.get(&after.message_id).unwrap().unwrap().outcome,
        MessageOutcome::Unknown
    );
}

#[test]
fn same_nonterminal_outcome_at_deadline_cannot_bypass_expiry() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let pending = journal
        .append_pending(draft("exchange-idempotent-pending", "pending"))
        .unwrap();
    journal.mark_dispatch_started(&pending.message_id).unwrap();
    let transport = journal
        .append_pending(draft("exchange-idempotent-transport", "transport"))
        .unwrap();
    journal
        .mark_dispatch_started(&transport.message_id)
        .unwrap();
    journal
        .transition_outcome(
            &transport.message_id,
            MessageOutcome::TransportAccepted,
            1_010,
        )
        .unwrap();

    assert_eq!(
        journal
            .transition_outcome(&pending.message_id, MessageOutcome::Pending, 21_000)
            .unwrap(),
        OutcomeTransitionResult::LateIgnored
    );
    assert_eq!(
        journal
            .transition_outcome(
                &transport.message_id,
                MessageOutcome::TransportAccepted,
                21_000,
            )
            .unwrap(),
        OutcomeTransitionResult::LateIgnored
    );
    let explicitly_unknown = journal
        .append_pending(draft("exchange-explicit-unknown", "unknown"))
        .unwrap();
    journal
        .mark_dispatch_started(&explicitly_unknown.message_id)
        .unwrap();
    assert_eq!(
        journal
            .transition_outcome(
                &explicitly_unknown.message_id,
                MessageOutcome::Unknown,
                21_000,
            )
            .unwrap(),
        OutcomeTransitionResult::Applied
    );
    drop(journal);

    let journal = MessageJournal::open(&store_dir).unwrap();
    for message in [&pending, &transport, &explicitly_unknown] {
        assert_eq!(
            journal.get(&message.message_id).unwrap().unwrap().outcome,
            MessageOutcome::Unknown
        );
    }
}

#[test]
fn backdated_outcome_evidence_and_decreasing_history_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let message = journal
        .append_pending(draft("exchange-backdated", "chronological"))
        .unwrap();
    journal.mark_dispatch_started(&message.message_id).unwrap();
    journal
        .transition_outcome(
            &message.message_id,
            MessageOutcome::TransportAccepted,
            1_010,
        )
        .unwrap();
    assert!(journal
        .transition_outcome(&message.message_id, MessageOutcome::Refused, 1_009)
        .is_err());
    journal
        .transition_outcome(&message.message_id, MessageOutcome::Unknown, 1_020)
        .unwrap();
    drop(journal);

    let path = MessageJournal::path_under_store(&store_dir);
    let mut file =
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap();
    file["messages"][0]["outcome_history"][2]["at_ms"] = serde_json::json!(1_009);
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    assert!(MessageJournal::open(&store_dir).is_err());
}

/// The state a crash leaves when it comes after the journal append and before
/// the text reaches the recipient's socket, whether or not the exchange was
/// committed: a pending entry whose dispatch never started. Recovery settles
/// it refused, which states what is known: the text was never sent.
#[test]
fn an_attempt_whose_dispatch_never_started_recovers_refused() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let message = journal
        .append_pending(draft("exchange-never-sent", "never written to a socket"))
        .unwrap();
    drop(journal);

    let mut journal = MessageJournal::open(&store_dir).unwrap();
    assert_eq!(journal.reconciliation_work(20_999).unwrap().len(), 1);
    assert!(journal.reconciliation_work(21_000).unwrap().is_empty());
    drop(journal);
    let journal = MessageJournal::open(&store_dir).unwrap();
    let recovered = journal.get(&message.message_id).unwrap().unwrap();
    assert_eq!(recovered.outcome, MessageOutcome::Refused);
    assert!(journal
        .projection_work()
        .unwrap()
        .iter()
        .any(|projection| projection.stage == MessageOutcome::Refused));
}

/// Once dispatch has started the text may have reached the recipient, so a
/// crash before `transport-accepted` still recovers `unknown`. A record
/// written before the marker existed has the same stored shape and the same
/// outcome.
#[test]
fn an_attempt_whose_dispatch_started_recovers_unknown() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let message = journal
        .append_pending(draft("exchange-maybe-sent", "maybe written"))
        .unwrap();
    let path = MessageJournal::path_under_store(&store_dir);
    let stored = |id: &str| -> serde_json::Value {
        let file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        file["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["message_id"] == id)
            .unwrap()
            .clone()
    };
    let before = stored(&message.message_id);
    journal.mark_dispatch_started(&message.message_id).unwrap();
    drop(journal);
    let after = stored(&message.message_id);
    assert_ne!(before, after, "the marker is durable before dispatch");
    let legacy_keys: Vec<&String> = after.as_object().unwrap().keys().collect();
    assert!(
        legacy_keys
            .iter()
            .all(|key| before.as_object().unwrap().contains_key(*key)),
        "a started dispatch is stored in the shape an older journal has"
    );

    let mut journal = MessageJournal::open(&store_dir).unwrap();
    assert!(journal.reconciliation_work(21_000).unwrap().is_empty());
    assert_eq!(
        journal.get(&message.message_id).unwrap().unwrap().outcome,
        MessageOutcome::Unknown
    );
}

/// The marker is the dispatch's claim: it is taken once, and never after the
/// entry has left `pending`. A second dispatch of the same entry, or one after
/// recovery settled it refused, fails before any byte is written.
#[test]
fn dispatch_starts_once_and_only_while_pending() {
    let temp = tempfile::tempdir().unwrap();
    let mut journal = MessageJournal::open(&temp.path().join("store")).unwrap();
    let once = journal
        .append_pending(draft("exchange-once", "send once"))
        .unwrap();
    journal.mark_dispatch_started(&once.message_id).unwrap();
    assert!(journal.mark_dispatch_started(&once.message_id).is_err());

    let settled = journal
        .append_pending(draft("exchange-settled", "settled first"))
        .unwrap();
    journal.reconciliation_work(21_000).unwrap();
    assert_eq!(
        journal.get(&settled.message_id).unwrap().unwrap().outcome,
        MessageOutcome::Refused
    );
    assert!(journal.mark_dispatch_started(&settled.message_id).is_err());
}

/// A refusal settled live after the deadline, for an attempt whose dispatch
/// never started, stays a refusal rather than being widened to `unknown`.
#[test]
fn a_late_refusal_of_an_undispatched_attempt_is_kept() {
    let temp = tempfile::tempdir().unwrap();
    let mut journal = MessageJournal::open(&temp.path().join("store")).unwrap();
    let message = journal
        .append_pending(draft("exchange-late-refusal", "refused late"))
        .unwrap();
    assert_eq!(
        journal
            .transition_outcome(&message.message_id, MessageOutcome::Refused, 21_000)
            .unwrap(),
        OutcomeTransitionResult::Applied
    );
    assert_eq!(
        journal.get(&message.message_id).unwrap().unwrap().outcome,
        MessageOutcome::Refused
    );
}
