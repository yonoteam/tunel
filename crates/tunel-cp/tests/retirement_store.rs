use tunel_cp::message_journal::{
    MessageDirection, MessageDraft, MessageJournal, MessageOutcome, PROJECTION_RECEIPT_VERSION,
};
use tunel_cp::retirement::{RetirementPhase, RetirementStore};

#[test]
fn retirement_tombstone_is_durable_before_later_effects() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut retirements = RetirementStore::open(&store_dir).unwrap();
    let initial = retirements.begin_retirement("resident-1", 5_000).unwrap();

    assert_eq!(initial.phase, RetirementPhase::Retiring);
    assert_eq!(
        retirements.next_phase("resident-1").unwrap(),
        Some(RetirementPhase::ControlRetired)
    );
    assert!(!retirements.permits_state_recreation("resident-1").unwrap());
    assert!(retirements
        .advance("resident-1", RetirementPhase::TraceDeleted, 5_001)
        .is_err());
    assert_eq!(
        retirements.get("resident-1").unwrap().unwrap().phase,
        RetirementPhase::Retiring
    );
    drop(retirements);

    let retirements = RetirementStore::open(&store_dir).unwrap();
    assert_eq!(
        retirements.get("resident-1").unwrap().unwrap().phase,
        RetirementPhase::Retiring
    );
    assert_eq!(
        retirements.next_phase("resident-1").unwrap(),
        Some(RetirementPhase::ControlRetired)
    );
    assert!(!retirements.permits_state_recreation("resident-1").unwrap());
}

#[test]
fn retirement_advances_only_through_the_five_durable_phases() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut retirements = RetirementStore::open(&store_dir).unwrap();
    retirements.begin_retirement("resident-2", 10_000).unwrap();
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    journal.retire_participant("resident-2", 10_000).unwrap();
    let ready = journal.trace_deletion_ready("resident-2").unwrap().unwrap();
    drop(journal);
    drop(retirements);

    for (offset, phase) in [
        RetirementPhase::ControlRetired,
        RetirementPhase::TraceDeleted,
        RetirementPhase::RegistryRemoved,
        RetirementPhase::Forgotten,
    ]
    .into_iter()
    .enumerate()
    {
        let mut retirements = RetirementStore::open(&store_dir).unwrap();
        let updated = if phase == RetirementPhase::TraceDeleted {
            retirements
                .advance_trace_deleted("resident-2", &ready, 10_001 + offset as u64)
                .unwrap()
        } else {
            retirements
                .advance("resident-2", phase, 10_001 + offset as u64)
                .unwrap()
        };
        assert_eq!(updated.phase, phase);
        assert!(!retirements.permits_state_recreation("resident-2").unwrap());
        drop(retirements);
    }

    let retirements = RetirementStore::open(&store_dir).unwrap();
    assert_eq!(retirements.next_phase("resident-2").unwrap(), None);
    assert_eq!(
        retirements.get("resident-2").unwrap().unwrap().phase,
        RetirementPhase::Forgotten
    );
}

#[test]
fn malformed_or_ambiguous_retirement_history_fails_closed_on_load() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut retirements = RetirementStore::open(&store_dir).unwrap();
    retirements.begin_retirement("resident-3", 20_000).unwrap();
    drop(retirements);
    let path = RetirementStore::path_under_store(&store_dir);
    let valid_file = std::fs::read(&path).unwrap();

    let mut unknown = serde_json::from_slice::<serde_json::Value>(&valid_file).unwrap();
    unknown["unexpected"] = serde_json::Value::Bool(true);
    std::fs::write(&path, serde_json::to_vec(&unknown).unwrap()).unwrap();
    assert!(RetirementStore::open(&store_dir).is_err());

    let mut impossible = serde_json::from_slice::<serde_json::Value>(&valid_file).unwrap();
    impossible["retirements"][0]["phase"] = serde_json::json!("Forgotten");
    std::fs::write(&path, serde_json::to_vec(&impossible).unwrap()).unwrap();
    assert!(RetirementStore::open(&store_dir).is_err());

    let mut duplicate = serde_json::from_slice::<serde_json::Value>(&valid_file).unwrap();
    let first = duplicate["retirements"][0].clone();
    duplicate["retirements"].as_array_mut().unwrap().push(first);
    std::fs::write(&path, serde_json::to_vec(&duplicate).unwrap()).unwrap();
    assert!(RetirementStore::open(&store_dir).is_err());
}

#[test]
fn trace_deletion_requires_durable_survivor_projection_evidence() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut journal = MessageJournal::open(&store_dir).unwrap();
    let message = journal
        .append_pending(MessageDraft {
            exchange_id: "exchange-retirement-evidence".into(),
            sender_id: "survivor".into(),
            sender_name: "Survivor".into(),
            recipient_id: "retiring-resident".into(),
            recipient_name: "Retiring".into(),
            direction: MessageDirection::CoordinatorToResident,
            created_at_ms: 1_000,
            text: "in-flight input".into(),
            native_context: None,
        })
        .unwrap();
    assert!(journal
        .record_projection_receipt(
            &message.message_id,
            "survivor",
            MessageOutcome::Pending,
            PROJECTION_RECEIPT_VERSION,
        )
        .unwrap());
    assert!(journal
        .record_projection_receipt(
            &message.message_id,
            "retiring-resident",
            MessageOutcome::Pending,
            PROJECTION_RECEIPT_VERSION,
        )
        .unwrap());
    let mut retirements = RetirementStore::open(&store_dir).unwrap();
    retirements
        .begin_retirement("retiring-resident", 1_000)
        .unwrap();
    journal
        .retire_participant("retiring-resident", 1_001)
        .unwrap();
    retirements
        .advance("retiring-resident", RetirementPhase::ControlRetired, 1_002)
        .unwrap();
    assert!(journal
        .trace_deletion_ready("retiring-resident")
        .unwrap()
        .is_none());
    assert!(retirements
        .advance("retiring-resident", RetirementPhase::TraceDeleted, 1_003)
        .is_err());
    drop(journal);
    drop(retirements);

    let mut journal = MessageJournal::open(&store_dir).unwrap();
    assert!(journal
        .trace_deletion_ready("retiring-resident")
        .unwrap()
        .is_none());
    assert!(journal
        .record_projection_receipt(
            &message.message_id,
            "survivor",
            MessageOutcome::Unknown,
            PROJECTION_RECEIPT_VERSION,
        )
        .unwrap());
    let ready = journal
        .trace_deletion_ready("retiring-resident")
        .unwrap()
        .expect("all survivor projections are durable");
    let other_ready = journal
        .retire_participant("another-retiring-resident", 1_004)
        .unwrap();
    assert!(other_ready.is_empty());
    let other_ready = journal
        .trace_deletion_ready("another-retiring-resident")
        .unwrap()
        .expect("empty retired participant has no survivor projection debt");
    let other_store_dir = temp.path().join("other-store");
    let mut other_journal = MessageJournal::open(&other_store_dir).unwrap();
    other_journal
        .retire_participant("retiring-resident", 1_004)
        .unwrap();
    let wrong_store_ready = other_journal
        .trace_deletion_ready("retiring-resident")
        .unwrap()
        .unwrap();
    drop(other_journal);
    assert!(journal
        .record_projection_receipt(
            &message.message_id,
            "survivor",
            MessageOutcome::HarnessAccepted,
            PROJECTION_RECEIPT_VERSION,
        )
        .is_err());
    assert_eq!(
        journal
            .transition_outcome(&message.message_id, MessageOutcome::HarnessAccepted, 1_005,)
            .unwrap(),
        tunel_cp::message_journal::OutcomeTransitionResult::LateIgnored
    );
    assert_eq!(
        journal
            .trace_deletion_ready("retiring-resident")
            .unwrap()
            .unwrap(),
        ready
    );
    drop(journal);

    let mut retirements = RetirementStore::open(&store_dir).unwrap();
    assert!(retirements
        .advance_trace_deleted("retiring-resident", &wrong_store_ready, 1_006)
        .is_err());
    assert!(retirements
        .advance_trace_deleted("retiring-resident", &other_ready, 1_006)
        .is_err());
    assert_eq!(
        retirements
            .advance_trace_deleted("retiring-resident", &ready, 1_007)
            .unwrap()
            .phase,
        RetirementPhase::TraceDeleted
    );
    drop(retirements);

    let retirements = RetirementStore::open(&store_dir).unwrap();
    assert_eq!(
        retirements.get("retiring-resident").unwrap().unwrap().phase,
        RetirementPhase::TraceDeleted
    );
}
