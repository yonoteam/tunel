use proto::push::{NotifyKind, PushKind};

/// The words are written out rather than read from `PushKind::as_wire`, so a
/// renamed word fails here instead of changing the bytes on both ends of the
/// internal link and the push payload at once.
#[test]
fn every_known_kind_serializes_to_its_historical_word() {
    let table = [
        (PushKind::ResidentExited, "\"resident_exited\""),
        (PushKind::ApprovalRequested, "\"approval_requested\""),
        (PushKind::TraceStoreFailed, "\"trace_store_failed\""),
        (PushKind::DeployRequested, "\"deploy_requested\""),
        (PushKind::RootRequested, "\"root_requested\""),
    ];
    assert_eq!(table.len(), PushKind::ALL.len(), "a kind is missing here");
    for (kind, bytes) in table {
        assert_eq!(
            serde_json::to_string(&NotifyKind::from(kind)).unwrap(),
            bytes
        );
    }
}

/// A newer control plane can send a word this build does not list. The
/// message must still decode, and the word must be re-encoded unchanged.
#[test]
fn an_unrecognised_word_round_trips_unchanged() {
    let decoded: NotifyKind = serde_json::from_str("\"future_kind\"").unwrap();
    assert_eq!(decoded, NotifyKind::Unrecognised("future_kind".to_string()));
    assert_eq!(serde_json::to_string(&decoded).unwrap(), "\"future_kind\"");
}

#[test]
fn a_known_word_decodes_as_known() {
    for kind in PushKind::ALL {
        let decoded: NotifyKind = serde_json::from_str(&format!("\"{}\"", kind.as_wire())).unwrap();
        assert_eq!(decoded, NotifyKind::Known(kind));
        assert_eq!(
            NotifyKind::from_word(kind.as_wire()),
            NotifyKind::Known(kind)
        );
    }
}
