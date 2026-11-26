use super::*;

/// Every state word is distinct. Two states sharing a word would make the
/// phone unable to tell them apart.
#[test]
fn resident_state_words_are_closed() {
    fn classified(state: ResidentState) -> bool {
        match state {
            ResidentState::Starting
            | ResidentState::Running
            | ResidentState::HandingOff
            | ResidentState::HandedOff
            | ResidentState::Stopped
            | ResidentState::Reconfiguring
            | ResidentState::Unreachable => ResidentState::ALL.contains(&state),
        }
    }
    for state in [
        ResidentState::Starting,
        ResidentState::Running,
        ResidentState::HandingOff,
        ResidentState::HandedOff,
        ResidentState::Stopped,
        ResidentState::Reconfiguring,
        ResidentState::Unreachable,
    ] {
        assert!(classified(state), "missing {state:?}");
    }
    let mut words = std::collections::BTreeSet::new();
    for state in ResidentState::ALL {
        assert!(words.insert(state.as_wire()));
        // The registry file is written through serde, and `registry.rs`
        // sends `as_wire()` to the phone. These are two independent
        // producers of the same words, and only the two assertions below
        // tie them together: a variant rename could change one and not the
        // other and both would still compile.
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(json, format!("\"{}\"", state.as_wire()));
        assert_eq!(serde_json::from_str::<ResidentState>(&json).unwrap(), state);
    }
    assert_eq!(words.len(), 7, "{words:?}");
}

/// The subtypes are written to a durable trace through serde, and renderers
/// compare them against `as_subtype`. This ties the two producers of the
/// same seven words together, as `resident_state_words_are_closed` does for
/// the state words.
#[test]
fn serde_encoding_matches_as_subtype_for_every_mark() {
    let all = [
        MarkKind::PickedUp,
        MarkKind::Resumed,
        MarkKind::Interrupted,
        MarkKind::HandedOff,
        MarkKind::Stopped,
        MarkKind::Exited,
        MarkKind::Unreachable,
    ];
    for kind in all {
        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(json, format!("\"{}\"", kind.as_subtype()), "{kind:?}");
        let round_tripped: MarkKind = serde_json::from_str(&json).unwrap();
        assert_eq!(round_tripped, kind);
    }
}

/// The eighth kind is the only one with fields, so its encoding is the one
/// that can change unnoticed. It is stored in the registry file between the
/// process that refused a command and the daemon that appends the record,
/// and a registry file that fails to parse loses every resident's unit name.
///
/// Its two words are checked as well as round-tripped, because a reader of
/// the trace receives them instead of a sentence.
#[test]
fn a_refusal_survives_the_registry_file_it_waits_in() {
    let kind = MarkKind::Refused {
        command: proto::link::RefusedCommand::Stop,
        because: proto::link::RefusalReason::MissingField,
    };
    assert_eq!(kind.as_subtype(), "refused");
    let json = serde_json::to_string(&kind).unwrap();
    assert_eq!(
        json,
        r#"{"refused":{"command":"stop","because":"missing_field"}}"#
    );
    assert_eq!(serde_json::from_str::<MarkKind>(&json).unwrap(), kind);
}

/// Two vocabularies share one wire. A mark subtype written in kebab-case
/// would be a word no renderer matches, stored in traces permanently. And
/// `handed_off` and `picked_up` must keep the exact spellings stored traces
/// already hold, since a rename would leave every stored record unmatched.
#[test]
fn mark_subtypes_are_snake_case_and_reuse_the_two_that_already_exist() {
    assert_eq!(MarkKind::HandedOff.as_subtype(), "handed_off");
    assert_eq!(MarkKind::PickedUp.as_subtype(), "picked_up");
    for kind in [
        MarkKind::PickedUp,
        MarkKind::Resumed,
        MarkKind::Interrupted,
        MarkKind::HandedOff,
        MarkKind::Stopped,
        MarkKind::Exited,
        MarkKind::Unreachable,
        MarkKind::Refused {
            command: proto::link::RefusedCommand::ApprovalResponse,
            because: proto::link::RefusalReason::UnknownField,
        },
    ] {
        let word = kind.as_subtype();
        assert!(!word.contains('-'), "{word} is spelled like a state word");
    }
    // The refusal's two words follow the same rule: they are read back from
    // stored traces, and the phone matches them against a table.
    assert!(!proto::link::RefusedCommand::ApprovalResponse
        .as_wire()
        .contains('-'));
    assert!(!proto::link::RefusalReason::UnknownField
        .as_wire()
        .contains('-'));
}

// The phone mirrors the trace's control-plane vocabulary by hand. The tests
// below fix the Rust side by value: the exact bytes each subtype writes, which
// keys each subtype carries, and which keys are omitted.

/// A mark without a reason writes exactly three keys. The `reason` key must be
/// absent rather than null: a phone that treats a present `reason` as text to show
/// would draw an empty explanation under every ordinary stop.
#[test]
fn a_plain_mark_writes_its_three_keys_and_no_others() {
    let body = MarkerBody::of(MarkKind::Stopped, 1_786_713_766_236, None).to_body();
    assert_eq!(
        body,
        serde_json::json!({
            "type": "tunel",
            "subtype": "stopped",
            "state_since": 1_786_713_766_236u64,
        })
    );
}

/// The one mark with a sentence writes it under `reason`, and the sentence
/// is the server's own constant, not text a sender chose.
#[test]
fn a_mark_with_an_account_writes_it_under_reason() {
    let body = MarkerBody::of(
        MarkKind::Stopped,
        7,
        Some(REASON_CONNECTION_REFUSED.to_string()),
    )
    .to_body();
    assert_eq!(
        body,
        serde_json::json!({
            "type": "tunel",
            "subtype": "stopped",
            "state_since": 7u64,
            "reason": REASON_CONNECTION_REFUSED,
        })
    );
}

/// A refusal's two machine words are flat beside the subtype, the shape a
/// phone reads, and not the registry file's `{"refused":{…}}` that
/// `MarkKind`'s serde produces and no client receives. There is no sentence:
/// the phone composes the text a person reads for a refusal from the two
/// words.
#[test]
fn a_refusal_writes_its_two_words_flat_and_no_sentence() {
    let body = MarkerBody::of(
        MarkKind::Refused {
            command: proto::link::RefusedCommand::Stop,
            because: proto::link::RefusalReason::MissingField,
        },
        42,
        None,
    )
    .to_body();
    assert_eq!(
        body,
        serde_json::json!({
            "type": "tunel",
            "subtype": "refused",
            "command": "stop",
            "because": "missing_field",
            "state_since": 42u64,
        })
    );
    // The registry's spelling of the same mark, asserted beside the wire
    // form, because the two types exist so that neither shape is written
    // where the other belongs.
    assert_eq!(
        serde_json::to_value(MarkKind::Refused {
            command: proto::link::RefusedCommand::Stop,
            because: proto::link::RefusalReason::MissingField,
        })
        .unwrap(),
        serde_json::json!({"refused": {"command": "stop", "because": "missing_field"}})
    );
}

/// A body parsed from the wire serializes back to the same bytes. A type that
/// wrote back a different shape would change the protocol when a
/// construction site was moved onto it.
#[test]
fn a_marker_body_round_trips_to_the_bytes_it_was_read_from() {
    for body in [
        serde_json::json!({"type":"tunel","subtype":"handed_off","state_since":1u64}),
        serde_json::json!({
            "type":"tunel","subtype":"unreachable","state_since":2u64,
            "reason": REASON_UNREACHABLE,
        }),
        serde_json::json!({
            "type":"tunel","subtype":"refused","command":"notify",
            "because":"wrong_type","state_since":3u64,
        }),
    ] {
        let parsed: MarkerBody = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(parsed.to_body(), body);
    }
}

/// Every mark kind writes a subtype word in `MarkDetail::SUBTYPES`, and the
/// list holds no word the marks cannot produce. The phone's mirror is checked
/// against the list: a listed word nothing writes is an unreachable client
/// branch, and a written word missing from the list is a record the client
/// has no rule for.
#[test]
fn every_mark_reaches_the_wire_under_a_declared_subtype() {
    let every = [
        MarkKind::PickedUp,
        MarkKind::Resumed,
        MarkKind::Interrupted,
        MarkKind::HandedOff,
        MarkKind::Stopped,
        MarkKind::Exited,
        MarkKind::Unreachable,
        MarkKind::Refused {
            command: proto::link::RefusedCommand::Chat,
            because: proto::link::RefusalReason::Malformed,
        },
    ];
    let written: std::collections::BTreeSet<&str> = every
        .iter()
        .map(|kind| {
            let body = MarkerBody::of(*kind, 0, None).to_body();
            let subtype = body["subtype"]
                .as_str()
                .expect("a subtype word")
                .to_string();
            assert_eq!(
                subtype,
                kind.as_subtype(),
                "{kind:?} says one word and writes another"
            );
            kind.as_subtype()
        })
        .collect();
    assert_eq!(
        written,
        MarkDetail::SUBTYPES.into_iter().collect(),
        "the declared subtype list and what the marks actually write are not the same set"
    );
    assert_eq!(written.len(), 8, "two marks share one subtype word");
}
