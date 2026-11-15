use super::*;

/// Every word is distinct. Two states sharing one would put the defect this
/// module exists to remove straight back on the wire.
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
        // The registry file goes through serde; `registry.rs` sends
        // `as_wire()` to the phone. Those are two independent producers
        // of the same words, and nothing but these two lines ties them
        // together: a variant rename could change one and not the other
        // and both would still compile.
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(json, format!("\"{}\"", state.as_wire()));
        assert_eq!(serde_json::from_str::<ResidentState>(&json).unwrap(), state);
    }
    assert_eq!(words.len(), 7, "{words:?}");
}

/// The subtypes go into a durable trace through serde and are compared
/// against `as_subtype` by whatever renders them. Two independent
/// producers of the same seven words, tied together here the way
/// `resident_state_words_are_closed` ties the state words.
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

/// The eighth kind is the one that carries something, so its encoding is
/// the one that can drift without anything noticing: it lives in the
/// registry file between the process that refused a command and the daemon
/// that writes the record, and a registry that fails to parse takes every
/// resident's unit name with it.
///
/// Its two words are checked here as well as round-tripped, because they
/// are what a reader of the trace is given instead of a sentence.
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

/// Two vocabularies travel on one wire and they are not the same one. A
/// mark subtype that came out kebab-case would be a word no renderer is
/// looking for, sitting in stored traces for good; and `handed_off` and
/// `picked_up` must stay the exact spellings the trace already holds,
/// since a rename here strands every record already written.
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
    // The refusal's own two words ride the same rule: they are read back
    // out of stored traces, and the phone matches them against a table.
    assert!(!proto::link::RefusedCommand::ApprovalResponse
        .as_wire()
        .contains('-'));
    assert!(!proto::link::RefusalReason::UnknownField
        .as_wire()
        .contains('-'));
}

// -- The marker body ---------------------------------------------------
//
// The trace's control-plane vocabulary is mirrored by hand on the phone,
// and until this round the only statement that the two agreed was a
// sentence of prose on each side. These pin the Rust half by value: the
// exact bytes each subtype puts on the wire, which keys ride with which
// subtype, and which keys are left out entirely.

/// A mark with nothing to explain writes three keys and no more. `reason`
/// absent rather than null is load bearing: a phone that reads a present
/// `reason` as "there is something to say here" would draw an empty
/// account under every ordinary stop.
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

/// The one mark that carries a sentence carries it under `reason`, and the
/// sentence is the server's own — not anything a sender chose.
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

/// A refusal's two machine words sit flat beside the subtype, which is the
/// shape a phone reads — not the registry file's `{"refused":{…}}`, which
/// is what `MarkKind`'s own serde produces and which no client has ever
/// seen. And there is no sentence: the words a person is shown for a
/// refusal are composed on the phone from these two.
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
    // The registry's own spelling of the same mark, side by side, because
    // reading one for the other is the mistake this pair of types exists
    // to make impossible.
    assert_eq!(
        serde_json::to_value(MarkKind::Refused {
            command: proto::link::RefusedCommand::Stop,
            because: proto::link::RefusalReason::MissingField,
        })
        .unwrap(),
        serde_json::json!({"refused": {"command": "stop", "because": "missing_field"}})
    );
}

/// A body read off the wire re-emits the bytes it came from. A type that
/// parsed the protocol and wrote a different one back would rewrite it the
/// first time a construction site was ported onto it.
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

/// Every mark the machine can owe reaches the wire under a word the
/// declared list holds, and the list holds nothing the marks cannot
/// produce. The list is what a mirror on the other language is checked
/// against; a word in it that nothing writes is a client branch that can
/// never be reached, and a mark whose word is missing from it is a record
/// the client has no rule for.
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
