//! What a signed payload is allowed to say.
//!
//! Two shapes are refused here:
//!
//! * a signed command whose **target is outside the signature**. A reader
//!   that fell back to the unsigned outer routing field when the payload named
//!   no model would let a frame with no signed target be pointed at any
//!   resident in transit. `SignedAction` has no such fallback, and an absent
//!   target is a refusal.
//! * an absent target read as `""` rather than refused, which is what
//!   `unwrap_or_default()` produces.
//!
//! Each assertion was shown failing against a parser mutated to default the
//! target, to map an unknown mode to the stronger stop, or to ignore a
//! surplus field.

use proto::action::{ActionError, Compact, SetHarnessModel, SignedAction, StopMode};
use proto::link::RefusalReason;

#[path = "common/signed_payloads.rs"]
mod signed_payloads;

fn dictate_begin_payload() -> serde_json::Value {
    serde_json::json!({
        "action": "dictate_begin", "model_id": "m1", "request_id": "phone-1",
        "left_context": "before ", "right_context": " after", "nonce": "begin-1",
        "issued_at": 123456789
    })
}

#[test]
fn dictation_begin_carries_exact_signed_fields_and_independent_replay_accessors() {
    let payload = dictate_begin_payload();
    let action = parse(payload.clone()).expect("a signed dictation begin parses");
    assert_eq!(action.name(), "dictate_begin");
    assert_eq!(action.nonce(), "begin-1");
    assert_eq!(action.issued_at(), 123456789);
    let SignedAction::DictateBegin(begin) = &action else {
        panic!("a begin parsed as another action");
    };
    assert_eq!(begin.model_id, "m1");
    assert_eq!(begin.request_id, "phone-1");
    assert_eq!(begin.left_context, "before ");
    assert_eq!(begin.right_context, " after");
    assert_eq!(serde_json::to_value(action).unwrap(), payload);
}

#[test]
fn dictation_begin_requires_closed_fields_and_nonempty_identity_and_nonce() {
    for field in ["model_id", "request_id", "nonce"] {
        let mut empty = dictate_begin_payload();
        empty[field] = serde_json::json!("");
        assert!(parse(empty).is_err(), "empty {field} must be refused");
    }
    for field in [
        "model_id",
        "request_id",
        "left_context",
        "right_context",
        "nonce",
        "issued_at",
    ] {
        let mut missing = dictate_begin_payload();
        missing.as_object_mut().unwrap().remove(field);
        assert!(parse(missing).is_err(), "missing {field} must be refused");
    }
    let mut surplus = dictate_begin_payload();
    surplus["device_id"] = serde_json::json!("another-phone");
    assert_eq!(refused(surplus).reason(), RefusalReason::UnknownField);
    let mut empty_context = dictate_begin_payload();
    empty_context["left_context"] = serde_json::json!("");
    empty_context["right_context"] = serde_json::json!("");
    assert!(parse(empty_context).is_ok());
}

#[test]
fn dictation_context_ceiling_counts_utf8_bytes_on_each_side() {
    let limit = proto::dictation::DICTATION_CONTEXT_MAX_BYTES;
    for field in ["left_context", "right_context"] {
        let mut payload = dictate_begin_payload();
        payload[field] = serde_json::json!("ø".repeat(limit / 2));
        assert!(
            parse(payload.clone()).is_ok(),
            "exactly the ceiling is admitted"
        );
        payload[field] = serde_json::json!(format!("{}x", "ø".repeat(limit / 2)));
        assert!(
            parse(payload).is_err(),
            "{field} past the UTF-8 byte ceiling is refused"
        );
    }
}

/// The payload as one JSON string, which is the exact byte sequence a
/// signature covers.
fn signed(payload: serde_json::Value) -> String {
    payload.to_string()
}

fn parse(payload: serde_json::Value) -> Result<SignedAction, ActionError> {
    SignedAction::from_payload_str(&signed(payload))
}

fn refused(payload: serde_json::Value) -> ActionError {
    match parse(payload.clone()) {
        Ok(action) => panic!("{payload} was accepted as {action:?}"),
        Err(err) => err,
    }
}

// ---------------------------------------------------------------- accepted

#[test]
fn a_stop_carries_its_target_and_its_nonce() {
    let SignedAction::Stop(stop) = parse(serde_json::json!({
        "action": "stop", "model_id": "tunel-a1b2", "nonce": "n1"
    }))
    .expect("a stop naming its target is well formed") else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(stop.model_id, "tunel-a1b2");
    assert_eq!(stop.nonce, "n1");
    // An absent mode reads as the stronger stop, which is what a client that
    // omits the field has always received.
    assert_eq!(stop.mode, StopMode::Stop);
}

#[test]
fn a_stop_may_ask_for_either_mode() {
    for (word, mode) in [("stop", StopMode::Stop), ("interrupt", StopMode::Interrupt)] {
        let SignedAction::Stop(stop) = parse(serde_json::json!({
            "action": "stop", "model_id": "m1", "mode": word, "nonce": "n1"
        }))
        .expect("both modes are on the wire today") else {
            panic!("parsed as the wrong action");
        };
        assert_eq!(stop.mode, mode, "mode {word}");
    }
}

#[test]
fn an_approval_response_needs_a_target_a_request_and_a_word() {
    let SignedAction::ApprovalResponse(answer) = parse(serde_json::json!({
        "action": "approval_response",
        "model_id": "m1", "request_id": "r1", "decision": "decline", "nonce": "n1"
    }))
    .expect("the three required fields are enough") else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(answer.model_id, "m1");
    assert_eq!(answer.request_id, "r1");
    assert_eq!(answer.decision, "decline");
    assert_eq!(answer.nonce, "n1");
    assert_eq!(answer.reply, None);
    assert_eq!(answer.suggestion, None);
}

#[test]
fn an_approval_response_may_carry_a_reply_and_a_suggestion() {
    let SignedAction::ApprovalResponse(answer) = parse(serde_json::json!({
        "action": "approval_response",
        "model_id": "m1", "request_id": "r1", "decision": "answer",
        "reply": "the second one", "suggestion": {"type": "rule", "rule": "Bash(ls:*)"},
        "nonce": "n1"
    }))
    .expect("both optional fields are on the wire today") else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(answer.reply.as_deref(), Some("the second one"));
    // The suggestion is kept as unparsed JSON. The control plane forwards it
    // only when it equals an offer the request itself made, and that
    // comparison needs the exact shape the harness sent.
    assert_eq!(
        answer.suggestion,
        Some(serde_json::json!({"type": "rule", "rule": "Bash(ls:*)"}))
    );
}

#[test]
fn a_card_level_note_travels_in_its_own_field_and_not_inside_the_reply() {
    // The note is the operator's text about a whole multi-question card. It
    // has its own field because `reply` is one joined string that the harness
    // adapters split at `", "` to match each tapped label to its question. A
    // sentence placed in `reply` would be split at its commas, and a fragment
    // equal to an option's label would be recorded as a choice.
    let SignedAction::ApprovalResponse(answer) = parse(serde_json::json!({
        "action": "approval_response",
        "model_id": "m1", "request_id": "r1", "decision": "answer",
        "reply": "Postgres, Later", "note": "after the freeze, not before",
        "nonce": "n1"
    }))
    .expect("a note is a field of this action") else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(answer.reply.as_deref(), Some("Postgres, Later"));
    assert_eq!(answer.note.as_deref(), Some("after the freeze, not before"));
}

#[test]
fn an_answer_from_a_phone_that_predates_the_note_field_still_parses() {
    // The app and the server ship in one bundle, so a newer app never meets an
    // older server. A payload signed by an app built before the `note` field
    // existed is still valid input, and it must parse as having no note
    // rather than be refused as malformed, which would make the operator
    // answer again.
    let SignedAction::ApprovalResponse(answer) = parse(serde_json::json!({
        "action": "approval_response",
        "model_id": "m1", "request_id": "r1", "decision": "answer",
        "reply": "the second one", "nonce": "n1"
    }))
    .expect("an answer with no note is well formed") else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(answer.note, None);
}

#[test]
fn an_unreadable_decision_word_is_not_refused_here() {
    // A decision word the control plane cannot read is a malfunction, not a
    // decision. The control plane answers it with an `invalid` ack and leaves
    // the card pending. Refusing it at parse would replace that answerable
    // card with no answer.
    let SignedAction::ApprovalResponse(answer) = parse(serde_json::json!({
        "action": "approval_response",
        "model_id": "m1", "request_id": "r1", "decision": "perhaps", "nonce": "n1"
    }))
    .expect("the decision word is open, not a closed set") else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(answer.decision, "perhaps");
}

#[test]
fn a_launch_needs_a_path_and_creates_nothing_unless_asked() {
    let SignedAction::Launch(launch) =
        parse(serde_json::json!({"action": "launch", "path": "/srv/work", "nonce": "n1"}))
            .expect("a launch naming a path is well formed")
    else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(launch.path, "/srv/work");
    assert!(!launch.create, "an absent flag creates no directory");

    let SignedAction::Launch(launch) = parse(serde_json::json!({
        "action": "launch", "path": "/srv/work", "create": true, "nonce": "n1"
    }))
    .expect("the flag is on the wire today") else {
        panic!("parsed as the wrong action");
    };
    assert!(launch.create);
}

#[test]
fn a_legacy_launch_grants_neither_capability() {
    let SignedAction::Launch(launch) = parse(serde_json::json!({
        "action": "launch", "path": "/srv/work", "nonce": "n1"
    }))
    .expect("an older phone may omit the additive launch fields") else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(launch.name, None);
    assert!(!launch.coordinator);
    assert!(!launch.can_spawn);
}

#[test]
fn launch_name_and_capabilities_round_trip_inside_signed_bytes() {
    let payload = serde_json::json!({
        "action": "launch", "path": "/srv/work", "create": false, "name": "Coordinator",
        "coordinator": true, "can_spawn": true, "nonce": "n2", "issued_at": 42
    });
    let action = parse(payload.clone()).expect("the updated launch shape");
    assert_eq!(action.name(), "launch");
    assert_eq!(action.nonce(), "n2");
    assert_eq!(action.issued_at(), 42);
    assert_eq!(serde_json::to_value(action).unwrap(), payload);
}

#[test]
fn launch_additions_refuse_wrong_types() {
    for field in ["name", "coordinator", "can_spawn"] {
        let mut payload = serde_json::json!({
            "action": "launch", "path": "/srv/work", "nonce": "n1"
        });
        payload[field] = serde_json::json!([]);
        assert!(parse(payload).is_err(), "accepted a wrongly typed {field}");
    }
}

#[test]
fn a_resume_may_carry_a_first_message() {
    let SignedAction::Resume(resume) =
        parse(serde_json::json!({"action": "resume", "model_id": "m1", "nonce": "n1"}))
            .expect("a resume naming its target is well formed")
    else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(resume.model_id, "m1");
    assert_eq!(resume.prompt, None);

    let SignedAction::Resume(resume) = parse(serde_json::json!({
        "action": "resume", "model_id": "m1", "prompt": "carry on", "nonce": "n1"
    }))
    .expect("the prompt is on the wire today") else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(resume.prompt.as_deref(), Some("carry on"));
}

#[test]
fn a_forget_needs_only_its_target() {
    let SignedAction::Forget(forget) =
        parse(serde_json::json!({"action": "forget", "model_id": "m1", "nonce": "n1"}))
            .expect("a forget naming its target is well formed")
    else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(forget.model_id, "m1");
    assert_eq!(forget.nonce, "n1");
}

#[test]
fn forget_many_requires_a_nonempty_bounded_list() {
    let valid = serde_json::json!({
        "action": "forget_many", "model_ids": ["m1", "m2"],
        "nonce": "n0", "issued_at": 7
    });
    let action = parse(valid.clone()).expect("a nonempty in-limit list is valid");
    assert_eq!(action.name(), "forget_many");
    assert_eq!(action.nonce(), "n0");
    assert_eq!(action.issued_at(), 7);
    assert_eq!(serde_json::to_value(action).unwrap(), valid);

    let empty = refused(serde_json::json!({
        "action": "forget_many", "model_ids": [], "nonce": "n1"
    }));
    assert!(matches!(empty, ActionError::Malformed { .. }));

    let ids = vec!["m"; proto::action::MAX_FORGET_MANY + 1];
    let oversized = refused(serde_json::json!({
        "action": "forget_many", "model_ids": ids, "nonce": "n2"
    }));
    assert!(matches!(oversized, ActionError::Malformed { .. }));
}

#[test]
fn resident_names_have_a_protocol_character_limit() {
    assert_eq!(proto::action::MAX_RESIDENT_NAME_CHARS, 80);
}

#[test]
fn the_action_word_is_readable_without_matching_every_variant() {
    // A payload signed for one action must not be re-kinded into another, so
    // the handler compares the parsed action's word against the frame kind.
    // Each nonce differs, so returning one action's nonce for another fails
    // here instead of matching a shared literal.
    for (payload, word) in [
        (
            serde_json::json!({"action": "stop", "model_id": "m", "nonce": "n-stop"}),
            "stop",
        ),
        (
            serde_json::json!({"action": "approval_response", "model_id": "m", "request_id": "r",
                               "decision": "allow", "nonce": "n-approval_response"}),
            "approval_response",
        ),
        (
            serde_json::json!({"action": "launch", "path": "/p", "nonce": "n-launch"}),
            "launch",
        ),
        (
            serde_json::json!({"action": "resume", "model_id": "m", "nonce": "n-resume"}),
            "resume",
        ),
        (
            serde_json::json!({"action": "forget", "model_id": "m", "nonce": "n-forget"}),
            "forget",
        ),
    ] {
        let action = parse(payload).expect("well formed");
        assert_eq!(action.name(), word);
        assert_eq!(action.nonce(), format!("n-{word}"));
    }
}

#[test]
fn the_signed_envelope_is_read_from_its_payload_string() {
    let keys = proto::identity::Keys::generate();
    let body = proto::identity::signed_body(
        &keys,
        &serde_json::json!({"action": "forget", "model_id": "m1", "nonce": "n1"}),
    );
    let SignedAction::Forget(forget) =
        SignedAction::from_signed_body(&body).expect("the envelope carries a forget")
    else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(forget.model_id, "m1");
}

// --------------------------------------------------------------- rejected

#[test]
fn a_stop_with_no_target_inside_the_signature_is_refused() {
    // `SignedAction` has no outer field to fall back to, so a signed stop
    // that names no target is refused instead of stopping anything.
    let err = refused(serde_json::json!({"action": "stop", "nonce": "n1"}));
    assert!(
        err.to_string().contains("model_id"),
        "the refusal must say what was missing: {err}"
    );
}

#[test]
fn an_approval_response_missing_any_required_field_is_refused() {
    let whole = serde_json::json!({
        "action": "approval_response",
        "model_id": "m1", "request_id": "r1", "decision": "allow", "nonce": "n1"
    });
    for field in ["model_id", "request_id", "decision", "nonce"] {
        let mut payload = whole.clone();
        payload.as_object_mut().expect("object").remove(field);
        let err = refused(payload);
        assert!(
            err.to_string().contains(field),
            "dropping {field} must be refused by name: {err}"
        );
    }
}

#[test]
fn an_absent_target_is_a_refusal_and_never_an_empty_one() {
    // A target defaulted to `""` would run the command against a session id
    // nobody signed for.
    for action in ["resume", "forget"] {
        let err = refused(serde_json::json!({"action": action, "nonce": "n1"}));
        assert!(
            err.to_string().contains("model_id"),
            "{action} without a target must be refused: {err}"
        );
    }
}

#[test]
fn every_action_needs_a_nonce() {
    for payload in [
        serde_json::json!({"action": "stop", "model_id": "m"}),
        serde_json::json!({"action": "approval_response", "model_id": "m",
                           "request_id": "r", "decision": "allow"}),
        serde_json::json!({"action": "launch", "path": "/p"}),
        serde_json::json!({"action": "resume", "model_id": "m"}),
        serde_json::json!({"action": "forget", "model_id": "m"}),
    ] {
        let err = refused(payload);
        assert!(
            err.to_string().contains("nonce"),
            "a nonceless action must be refused by name: {err}"
        );
    }
}

#[test]
fn a_launch_with_no_path_is_refused() {
    let err = refused(serde_json::json!({"action": "launch", "create": true, "nonce": "n1"}));
    assert!(err.to_string().contains("path"), "{err}");
}

#[test]
fn a_field_of_the_wrong_type_is_refused() {
    for payload in [
        serde_json::json!({"action": "stop", "model_id": 7, "nonce": "n"}),
        serde_json::json!({"action": "stop", "model_id": "m", "nonce": 7}),
        serde_json::json!({"action": "stop", "model_id": null, "nonce": "n"}),
        serde_json::json!({"action": "approval_response", "model_id": "m",
                           "request_id": "r", "decision": true, "nonce": "n"}),
        serde_json::json!({"action": "approval_response", "model_id": "m",
                           "request_id": "r", "decision": "answer", "reply": 7, "nonce": "n"}),
        // An untyped read that asks for a bool and finds the string `"true"`
        // takes the default without reporting an error.
        serde_json::json!({"action": "launch", "path": "/p", "create": "true", "nonce": "n"}),
        serde_json::json!({"action": "launch", "path": ["/p"], "nonce": "n"}),
        serde_json::json!({"action": "resume", "model_id": "m", "prompt": 7, "nonce": "n"}),
        serde_json::json!({"action": "forget", "model_id": ["m"], "nonce": "n"}),
    ] {
        refused(payload);
    }
}

#[test]
fn an_unknown_field_in_a_signed_payload_is_refused() {
    // A field the signer wrote and the server ignored changes the meaning of
    // what was signed, so an unknown field in signed bytes is refused. Only
    // signed bytes are strict. The envelope and every read path accept unknown
    // fields, which lets the protocol add fields without a version bump.
    for payload in [
        serde_json::json!({"action": "stop", "model_id": "m", "nonce": "n", "force": true}),
        serde_json::json!({"action": "approval_response", "model_id": "m", "request_id": "r",
                           "decision": "allow", "nonce": "n", "scope": "always"}),
        serde_json::json!({"action": "launch", "path": "/p", "nonce": "n", "env": {"A": "1"}}),
        serde_json::json!({"action": "resume", "model_id": "m", "nonce": "n", "fresh": true}),
        serde_json::json!({"action": "forget", "model_id": "m", "nonce": "n", "purge": true}),
    ] {
        let err = refused(payload);
        assert!(
            err.to_string().contains("unknown field"),
            "the refusal must name the surplus field: {err}"
        );
    }
}

#[test]
fn a_mode_nobody_recognises_is_refused_rather_than_read_as_the_stronger_stop() {
    // Mapping every word but `"interrupt"` to the stronger stop would kill
    // the resident outright when a client asked for a mode this server does
    // not have.
    for word in ["pause", "Interrupt", "", "soft"] {
        let err = refused(
            serde_json::json!({"action": "stop", "model_id": "m", "mode": word, "nonce": "n"}),
        );
        assert!(
            err.to_string().contains("mode") || err.to_string().contains(word),
            "mode {word:?} must be refused: {err}"
        );
    }
    refused(serde_json::json!({"action": "stop", "model_id": "m", "mode": 1, "nonce": "n"}));
    refused(serde_json::json!({"action": "stop", "model_id": "m", "mode": null, "nonce": "n"}));
}

#[test]
fn an_action_this_server_does_not_have_is_refused() {
    refused(serde_json::json!({"action": "reboot", "nonce": "n"}));
    refused(serde_json::json!({"action": 7, "nonce": "n"}));
    refused(serde_json::json!({"model_id": "m", "nonce": "n"}));
}

#[test]
fn a_payload_that_is_not_an_object_is_refused() {
    assert!(SignedAction::from_payload_str("\"stop\"").is_err());
    assert!(SignedAction::from_payload_str("null").is_err());
    assert!(SignedAction::from_payload_str("").is_err());
    assert!(SignedAction::from_payload_str("{").is_err());
}

#[test]
fn a_field_written_twice_in_the_signed_bytes_is_refused() {
    // Reading a signed payload through `serde_json::Value` keeps the last of
    // two identical keys and discards the first, so two different targets
    // under one signature would resolve to one of them without an error.
    // Parsing the signed bytes directly refuses the payload instead.
    let err = SignedAction::from_payload_str(
        r#"{"action":"stop","model_id":"m1","model_id":"m2","nonce":"n"}"#,
    )
    .expect_err("two targets under one signature is not a command");
    assert!(err.to_string().contains("model_id"), "{err}");
}

#[test]
fn an_envelope_with_no_payload_string_is_refused() {
    // The caller verifies the signature, not this parser. A body with no
    // payload string has no signed bytes to read.
    for body in [
        serde_json::json!({"sig": "abc"}),
        // The signature covers a string, so an object under `payload` is not
        // signed bytes, even when it has the fields of a command.
        serde_json::json!({"payload": {"action": "stop", "model_id": "m", "nonce": "n"},
                           "sig": "abc"}),
        serde_json::json!(null),
    ] {
        let err = SignedAction::from_signed_body(&body).expect_err(&body.to_string());
        assert!(
            matches!(err, ActionError::NoPayload),
            "{body} has no signed bytes at all, which is not the same as \
             signed bytes that will not parse: {err}"
        );
    }
}

// ------------------------------------------------- why a refusal was refused

// A refused payload must also report which class of malformation it was, as
// one of the closed words a refusal record carries. Both enforcers classify
// the same error type, so each payload gets one class whichever process reads
// it.

/// Each class, paired with the payload shape that produces it. A reason is
/// read back from a durable trace long after the event, so a payload recorded
/// under the wrong class describes a fault that did not happen.
#[test]
fn each_class_of_malformation_is_reported_under_its_own_reason() {
    for (payload, reason, why) in [
        (
            serde_json::json!({"action": "forget", "nonce": "n"}),
            RefusalReason::MissingField,
            "a forget with no target",
        ),
        (
            serde_json::json!({"model_id": "m", "nonce": "n"}),
            RefusalReason::MissingField,
            "signed bytes naming no action at all",
        ),
        (
            serde_json::json!({"action": "launch", "path": "/p", "create": "true", "nonce": "n"}),
            RefusalReason::WrongType,
            "the string \"true\" where a flag was required",
        ),
        (
            serde_json::json!({"action": 7, "model_id": "m", "nonce": "n"}),
            RefusalReason::WrongType,
            "an action that is not even a word",
        ),
        (
            serde_json::json!({"action": "resume", "model_id": "m", "fresh": true, "nonce": "n"}),
            RefusalReason::UnknownField,
            "a field the signer wrote and this server would have ignored",
        ),
        (
            serde_json::json!({"action": "reboot", "nonce": "n"}),
            RefusalReason::UnknownAction,
            "an action this server does not have",
        ),
        (
            serde_json::json!("stop"),
            RefusalReason::Malformed,
            "signed bytes that are not an object",
        ),
    ] {
        assert_eq!(refused(payload).reason(), reason, "{why}");
    }
}

/// `serde` reports an unreadable action and an unreadable stop `mode` in
/// *identical* words, both "unknown variant `…`". The classifier therefore
/// reads the action word from the bytes before it reads `serde`'s message.
///
/// A classifier that used the message alone would record a stop asking for an
/// unsupported mode as an unknown command. That names the wrong field, in a
/// record the operator cannot check against the payload, because the record
/// deliberately does not carry the payload.
#[test]
fn an_unreadable_mode_is_a_wrong_type_and_never_an_unknown_action() {
    for word in ["pause", "Interrupt", "", "soft"] {
        let err = refused(
            serde_json::json!({"action": "stop", "model_id": "m", "mode": word, "nonce": "n"}),
        );
        assert!(
            err.to_string().starts_with("unknown variant"),
            "the premise of this test is that serde says the same thing about \
             a bad mode as about a bad action, and it no longer does: {err}"
        );
        assert_eq!(
            err.reason(),
            RefusalReason::WrongType,
            "a mode {word:?} this server does not have is a field it cannot \
             read, not a command it does not have"
        );
    }
    // The same message, where the action is the unknown variant.
    let err = refused(serde_json::json!({"action": "pause", "nonce": "n"}));
    assert!(err.to_string().starts_with("unknown variant"), "{err}");
    assert_eq!(err.reason(), RefusalReason::UnknownAction);
}

/// A body with no signed bytes differs from a payload that fails to parse,
/// but the operator sees both as refusals. It contains nothing to classify,
/// so it is reported as `Malformed`, the class that holds for any unreadable
/// input.
#[test]
fn a_body_with_no_signed_bytes_reports_malformed() {
    for body in [
        serde_json::json!({"sig": "abc"}),
        serde_json::json!({"payload": {"action": "stop"}, "sig": "abc"}),
        serde_json::json!(null),
    ] {
        let err = SignedAction::from_signed_body(&body).expect_err(&body.to_string());
        assert_eq!(err.reason(), RefusalReason::Malformed, "{body}");
    }
}

/// A refusal names a class and never a field. The name of a surplus field is
/// text the sender chose, and the operator reads the refusal record. The
/// error message stays on the machine that already holds the payload.
#[test]
fn no_class_carries_any_text_the_sender_chose() {
    let err = refused(serde_json::json!({
        "action": "stop", "model_id": "m", "nonce": "n", "cross-site-scripting": true
    }));
    assert_eq!(err.reason(), RefusalReason::UnknownField);
    assert!(
        !err.reason().as_wire().contains("cross-site"),
        "the reason word must carry nothing from the payload"
    );
}

#[test]
fn a_launch_naming_no_harness_is_a_claude_launch() {
    // An app built before the `harness` field signs a payload without it.
    // Refusing that payload would block launches from every enrolled device
    // that has not updated its app.
    let payload = r#"{"action":"launch","path":"/srv/p","nonce":"n1"}"#;
    match SignedAction::from_payload_str(payload).expect("parses") {
        SignedAction::Launch(l) => assert_eq!(l.harness, proto::harness::Harness::ClaudeCode),
        other => panic!("expected a launch, got {other:?}"),
    }
}

#[test]
fn a_launch_naming_codex_carries_it_out_of_the_signed_bytes() {
    // The harness is read from inside the signature, beside `path` and
    // `create`, never from the unsigned frame around it.
    let payload = r#"{"action":"launch","path":"/srv/p","harness":"codex","nonce":"n1"}"#;
    match SignedAction::from_payload_str(payload).expect("parses") {
        SignedAction::Launch(l) => assert_eq!(l.harness, proto::harness::Harness::Codex),
        other => panic!("expected a launch, got {other:?}"),
    }
}

#[test]
fn a_launch_naming_no_provider_serializes_without_the_keys() {
    let payload = r#"{"action":"launch","path":"/srv/p","nonce":"n1"}"#;
    let SignedAction::Launch(l) = SignedAction::from_payload_str(payload).expect("parses") else {
        panic!("expected a launch");
    };
    assert_eq!((l.provider.clone(), l.harness_model.clone()), (None, None));
    let out = serde_json::to_string(&SignedAction::Launch(l)).unwrap();
    assert!(
        !out.contains("provider") && !out.contains("harness_model"),
        "{out}"
    );
}

#[test]
fn a_launch_carries_provider_and_model_as_written() {
    let payload = r#"{"action":"launch","path":"/srv/p","harness":"codex","provider":"ollama","harness_model":"qwen3:0.6b","nonce":"n1"}"#;
    let a = SignedAction::from_payload_str(payload).expect("parses");
    let out = serde_json::to_string(&a).unwrap();
    assert!(
        out.contains(r#""provider":"ollama","harness_model":"qwen3:0.6b""#),
        "{out}"
    );
}

#[test]
fn a_launch_naming_an_unknown_provider_still_parses() {
    // The launch path refuses it later, with a reason the phone can show.
    let payload = r#"{"action":"launch","path":"/srv/p","provider":"openrouter","nonce":"n1"}"#;
    match SignedAction::from_payload_str(payload).expect("parses") {
        SignedAction::Launch(l) => assert_eq!(l.provider.as_deref(), Some("openrouter")),
        other => panic!("expected a launch, got {other:?}"),
    }
}

// ----------------------------------------------------------------- preview

#[test]
fn a_preview_names_the_file_it_wants_shown() {
    let a: SignedAction = serde_json::from_str(
        r#"{"action":"preview","model_id":"m1","path":"docs/report.pdf","nonce":"n1"}"#,
    )
    .expect("the shape a preview signs");
    assert!(matches!(a, SignedAction::Preview { .. }));
}

#[test]
fn a_preview_that_names_no_target_is_refused() {
    // An absent required field is refused, never read as an empty string,
    // because a defaulted target would run against a path nobody signed for.
    assert!(
        serde_json::from_str::<SignedAction>(r#"{"action":"preview","path":"a.pdf"}"#).is_err()
    );
    assert!(
        serde_json::from_str::<SignedAction>(r#"{"action":"preview","model_id":"m1"}"#).is_err()
    );
}

#[test]
fn a_preview_payload_is_closed_like_every_other_signed_one() {
    assert!(serde_json::from_str::<SignedAction>(
        r#"{"action":"preview","model_id":"m1","path":"a.pdf","extra":1}"#
    )
    .is_err());
}

#[test]
fn a_preview_may_omit_its_nonce() {
    // A preview's nonce is optional, unlike every other signed action's. A
    // preview mints a URL rather than acknowledging a command run against the
    // resident, so no in-flight request needs a correlation token.
    let SignedAction::Preview(preview) =
        parse(serde_json::json!({"action":"preview","model_id":"m1","path":"docs/report.pdf"}))
            .expect("a preview naming its target needs no nonce")
    else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(preview.model_id, "m1");
    assert_eq!(preview.path, "docs/report.pdf");
    assert_eq!(preview.nonce, None);
}

/// An installed app built before previews became PDF-only still signs
/// `scripts`, and signed actions refuse unknown fields. The field therefore
/// still parses: such a payload reads as an ordinary preview, and nothing acts
/// on the flag.
#[test]
fn an_old_signed_preview_with_scripts_true_is_accepted() {
    for scripts in [true, false] {
        let SignedAction::Preview(preview) = parse(serde_json::json!({
            "action": "preview", "model_id": "m1", "path": "report.pdf", "scripts": scripts
        }))
        .expect("a preview an older app signed") else {
            panic!("parsed as the wrong action");
        };
        assert_eq!(preview.model_id, "m1");
        assert_eq!(preview.path, "report.pdf");
    }
    parse(serde_json::json!({ "action": "preview", "model_id": "m1", "path": "report.pdf" }))
        .expect("a preview that names no flag");
}

// ---------------------------------------------------------------------------
// Compacting a resident's conversation.

#[test]
fn a_compact_action_round_trips_under_its_own_wire_word() {
    let action = SignedAction::Compact(Compact {
        model_id: "tunel-a3f9".into(),
        nonce: "abcd".into(),
        issued_at: 0,
    });
    let s = serde_json::to_string(&action).unwrap();
    assert!(
        s.contains("\"action\":\"compact\""),
        "the wire word moved: {s}"
    );
    assert_eq!(SignedAction::from_payload_str(&s).unwrap(), action);
}

#[test]
fn a_compact_payload_refuses_a_field_nobody_signed_for() {
    // Like every other signed action this one is `deny_unknown_fields`: a
    // field the signer wrote and the server ignored changes the meaning of
    // what was signed.
    assert!(SignedAction::from_payload_str(
        r#"{"action":"compact","model_id":"m","nonce":"n","mode":"hard"}"#
    )
    .is_err());
}

#[test]
fn a_compact_payload_missing_its_target_is_refused_not_defaulted() {
    // `model_id` selects whose conversation is discarded, so it is never
    // defaulted.
    assert!(SignedAction::from_payload_str(r#"{"action":"compact","nonce":"n"}"#).is_err());
}

#[test]
fn a_compact_carries_the_nonce_its_acknowledgement_quotes() {
    let action = SignedAction::Compact(Compact {
        model_id: "m".into(),
        nonce: "abcd".into(),
        issued_at: 0,
    });
    assert_eq!(action.nonce(), "abcd");
}

#[test]
fn compact_names_itself_and_no_other_action_names_it() {
    // The re-kinding check compares this word against the frame kind, so two
    // actions with the same word would let a payload signed for one be
    // delivered as the other.
    assert_eq!(
        SignedAction::Compact(Compact {
            model_id: "m".into(),
            nonce: "n".into(),
            issued_at: 0
        })
        .name(),
        "compact"
    );
}

// ---------------------------------------------------------------------------
// Choosing which model a resident's harness runs.

#[test]
fn a_set_harness_model_action_round_trips_under_its_own_wire_word() {
    let action = SignedAction::SetHarnessModel(SetHarnessModel {
        model_id: "tunel-a3f9".into(),
        harness_model: "sonnet".into(),
        nonce: "abcd".into(),
        issued_at: 0,
    });
    let s = serde_json::to_string(&action).unwrap();
    assert!(
        s.contains("\"action\":\"set_harness_model\""),
        "the wire word moved: {s}"
    );
    assert_eq!(SignedAction::from_payload_str(&s).unwrap(), action);
}

#[test]
fn a_set_harness_model_payload_refuses_a_field_nobody_signed_for() {
    // Like every other signed action this one is `deny_unknown_fields`: a
    // field the signer wrote and the server ignored changes the meaning of
    // what was signed.
    assert!(SignedAction::from_payload_str(
        r#"{"action":"set_harness_model","model_id":"m","harness_model":"opus","nonce":"n","effort":"high"}"#
    )
    .is_err());
}

#[test]
fn a_set_harness_model_payload_missing_its_target_is_refused_not_defaulted() {
    // `model_id` selects whose harness model changes, so it is never
    // defaulted. An empty resident id would apply a signed command to a
    // session nobody named.
    assert!(SignedAction::from_payload_str(
        r#"{"action":"set_harness_model","harness_model":"opus","nonce":"n"}"#
    )
    .is_err());
}

#[test]
fn a_set_harness_model_payload_missing_the_model_is_refused_not_defaulted() {
    // Only this action has a second field under the same rule. A defaulted
    // `harness_model` is an empty string, a model name the operator never
    // chose, which would reach the harness under the operator's signature.
    assert!(SignedAction::from_payload_str(
        r#"{"action":"set_harness_model","model_id":"m","nonce":"n"}"#
    )
    .is_err());
}

#[test]
fn a_set_harness_model_carries_the_nonce_its_acknowledgement_quotes() {
    let action = SignedAction::SetHarnessModel(SetHarnessModel {
        model_id: "m".into(),
        harness_model: "haiku".into(),
        nonce: "abcd".into(),
        issued_at: 0,
    });
    assert_eq!(action.nonce(), "abcd");
}

#[test]
fn set_harness_model_names_itself_and_no_other_action_names_it() {
    // The re-kinding check compares this word against the frame kind, so two
    // actions with the same word would let a payload signed for one be
    // delivered as the other.
    let switch = SignedAction::SetHarnessModel(SetHarnessModel {
        model_id: "m".into(),
        harness_model: "opus".into(),
        nonce: "n".into(),
        issued_at: 0,
    });
    assert_eq!(switch.name(), "set_harness_model");
    let compact = SignedAction::Compact(Compact {
        model_id: "m".into(),
        nonce: "n".into(),
        issued_at: 0,
    });
    assert_ne!(
        compact.name(),
        switch.name(),
        "the action nearest this one answers to the same word"
    );
}

#[test]
fn cancel_native_is_closed_fresh_and_cannot_be_re_kinded() {
    let payload = serde_json::json!({
        "action": "cancel_native",
        "model_id": "native-0123456789abcdef",
        "native_generation": 4,
        "issued_at": 1_800_000_000_000u64,
        "nonce": "n-cancel"
    });
    let SignedAction::CancelNative(cancel) =
        parse(payload.clone()).expect("a well-formed signed native cancellation")
    else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(cancel.model_id, "native-0123456789abcdef");
    assert_eq!(cancel.native_generation, 4);
    assert_eq!(cancel.issued_at, 1_800_000_000_000);
    assert_eq!(cancel.nonce, "n-cancel");

    let action = SignedAction::CancelNative(cancel);
    assert_eq!(action.name(), "cancel_native");
    assert_eq!(action.nonce(), "n-cancel");
    assert_eq!(action.issued_at(), 1_800_000_000_000);
    assert_eq!(serde_json::to_value(action).unwrap(), payload);

    for field in ["model_id", "native_generation", "nonce"] {
        let mut malformed = payload.clone();
        malformed.as_object_mut().unwrap().remove(field);
        assert!(parse(malformed).is_err(), "accepted missing {field}");
    }
    for field in ["model_id", "native_generation", "issued_at", "nonce"] {
        let mut malformed = payload.clone();
        malformed[field] = serde_json::json!([]);
        assert!(parse(malformed).is_err(), "accepted wrongly typed {field}");
    }
    let mut extra = payload.clone();
    extra["surplus"] = serde_json::json!(true);
    assert!(parse(extra).is_err(), "accepted a surplus signed field");

    let mut rekinded = payload;
    rekinded["action"] = serde_json::json!("stop");
    assert!(
        parse(rekinded).is_err(),
        "a native cancel was re-kinded as stop"
    );
}

#[test]
fn approval_response_defaults_to_harness_permission_and_types_write_grants() {
    use proto::action::ApprovalTargetKind;

    let legacy = parse(serde_json::json!({
        "action": "approval_response",
        "model_id": "m1", "request_id": "r1", "decision": "allow", "nonce": "n1"
    }))
    .expect("legacy approval response remains valid");
    let SignedAction::ApprovalResponse(legacy) = legacy else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(legacy.target_kind, ApprovalTargetKind::HarnessPermission);

    let write_grant = serde_json::json!({
        "action": "approval_response",
        "model_id": "m1", "request_id": "grant-1", "decision": "allow",
        "target_kind": "write_grant", "nonce": "n2"
    });
    let SignedAction::ApprovalResponse(answer) =
        parse(write_grant.clone()).expect("the distinct write-grant subtype is typed")
    else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(answer.target_kind, ApprovalTargetKind::WriteGrant);
    assert_eq!(
        serde_json::to_value(SignedAction::ApprovalResponse(answer)).unwrap(),
        serde_json::json!({
            "action": "approval_response", "model_id": "m1",
            "request_id": "grant-1", "decision": "allow",
            "target_kind": "write_grant", "nonce": "n2", "issued_at": 0
        })
    );

    for invalid in [serde_json::json!([]), serde_json::json!("spawn")] {
        let mut malformed = serde_json::json!({
            "action": "approval_response", "model_id": "m1", "request_id": "r1",
            "decision": "allow", "nonce": "n1"
        });
        malformed["target_kind"] = invalid;
        assert!(parse(malformed).is_err(), "accepted an invalid target kind");
    }
}

fn open_app_payload() -> serde_json::Value {
    serde_json::json!({
        "action": "open_app", "model_id": "m1", "path": "site", "screen": "ab12",
        "nonce": "open-1", "issued_at": 123456789
    })
}

#[test]
fn open_app_round_trips_and_names_itself() {
    let action = parse(open_app_payload()).expect("a signed open_app parses");
    assert_eq!(action.name(), "open_app");
    assert_eq!(action.nonce(), "open-1");
    assert_eq!(action.issued_at(), 123456789);
    let SignedAction::OpenApp(open) = &action else {
        panic!("an open_app parsed as another action");
    };
    assert_eq!(open.model_id, "m1");
    assert_eq!(open.path, "site");
    assert_eq!(open.screen, "ab12");
    let again = serde_json::to_value(&action).unwrap();
    assert_eq!(again, open_app_payload());
}

#[test]
fn open_app_refuses_unknown_fields() {
    let mut payload = open_app_payload();
    payload["port"] = serde_json::json!(8601);
    let err = parse(payload).expect_err("a surplus field changes what was signed");
    assert_eq!(err.reason(), RefusalReason::UnknownField);
}

#[test]
fn open_app_requires_a_nonempty_nonce_and_a_screen() {
    let mut absent = open_app_payload();
    absent.as_object_mut().unwrap().remove("nonce");
    assert!(parse(absent).is_err(), "an absent nonce is refused");
    let mut empty = open_app_payload();
    empty["nonce"] = serde_json::json!("");
    assert!(parse(empty).is_err(), "an empty nonce is refused");
    let mut no_screen = open_app_payload();
    no_screen.as_object_mut().unwrap().remove("screen");
    assert!(parse(no_screen).is_err(), "a screen is required");
}

// ---------------------------------------------------------------------------
// Asking which models a harness row offers at launch.

#[test]
fn launch_models_reads_its_row_nonce_and_stamp() {
    let action = parse(serde_json::json!({
        "action": "launch_models", "harness": "codex", "provider": "ollama",
        "nonce": "0a1b2c", "issued_at": 1_700_000_000_000u64
    }))
    .expect("a launch_models names a row and parses");
    assert_eq!(action.name(), "launch_models");
    assert_eq!(action.nonce(), "0a1b2c");
    assert_eq!(action.issued_at(), 1_700_000_000_000);
    let SignedAction::LaunchModels(ask) = &action else {
        panic!("a launch_models parsed as another action: {action:?}");
    };
    assert_eq!(ask.harness, proto::harness::Harness::Codex);
    assert_eq!(ask.provider.as_deref(), Some("ollama"));
    // Serializing the parsed action reproduces a payload that parses to the
    // same value.
    let again = serde_json::to_string(&action).unwrap();
    assert_eq!(SignedAction::from_payload_str(&again).unwrap(), action);
}

#[test]
fn launch_models_naming_no_harness_is_the_claude_row() {
    let action = parse(serde_json::json!({
        "action": "launch_models", "nonce": "ab", "issued_at": 5
    }))
    .expect("a launch_models naming no harness parses");
    let SignedAction::LaunchModels(ask) = &action else {
        panic!("a launch_models parsed as another action: {action:?}");
    };
    assert_eq!(ask.harness, proto::harness::Harness::ClaudeCode);
    assert_eq!(ask.provider, None);
    // The default Claude row omits `harness` and `provider` when serialized,
    // as `Launch` does.
    let written = serde_json::to_string(&action).unwrap();
    assert!(
        !written.contains("harness") && !written.contains("provider"),
        "the Claude row wrote fields it names by their absence: {written}"
    );
}

#[test]
fn launch_models_refuses_an_empty_nonce_and_an_unknown_field() {
    // An empty nonce spends nothing, so a command carrying one is not
    // single-use. Each replay of a captured frame would start the harness
    // again.
    let empty = refused(serde_json::json!({
        "action": "launch_models", "nonce": "", "issued_at": 5
    }));
    assert!(matches!(empty, ActionError::Malformed { .. }), "{empty:?}");
    let surplus = refused(serde_json::json!({
        "action": "launch_models", "nonce": "ab", "issued_at": 5, "model": "opus"
    }));
    assert_eq!(surplus.reason(), RefusalReason::UnknownField);
    let absent = refused(serde_json::json!({ "action": "launch_models", "issued_at": 5 }));
    assert_eq!(absent.reason(), RefusalReason::MissingField);
}

// ---------------------------------------------------------------------------
// One part of a whole-file save.

fn write_file_payload() -> serde_json::Value {
    serde_json::json!({
        "action": "write_file", "model_id": "tunel-a1b2", "path": "src/a.rs",
        "upload_id": "0a1b2c", "part": 1, "parts": 3, "base_sha256": "a".repeat(64),
        "text": "fn main() {}\r\n", "nonce": "w-1", "issued_at": 5
    })
}

#[test]
fn write_file_reads_every_field_from_the_signature() {
    let action = parse(write_file_payload()).expect("a write_file part parses");
    assert_eq!(action.name(), "write_file");
    assert_eq!(action.nonce(), "w-1");
    assert_eq!(action.issued_at(), 5);
    let SignedAction::WriteFile(part) = &action else {
        panic!("a write_file parsed as another action: {action:?}");
    };
    assert_eq!(part.model_id, "tunel-a1b2");
    assert_eq!(part.path, "src/a.rs");
    assert_eq!(part.upload_id, "0a1b2c");
    assert_eq!((part.part, part.parts), (1, 3));
    assert_eq!(part.text, "fn main() {}\r\n");
    let again = serde_json::to_string(&action).unwrap();
    assert_eq!(SignedAction::from_payload_str(&again).unwrap(), action);
}

/// The checks across fields are made at parse, so `tunneld` and the control
/// plane refuse the same payload, as `malformed`, before any nonce is spent.
#[test]
fn write_file_refuses_a_part_past_its_count_and_a_badly_shaped_id_or_hash() {
    let with = |field: &str, value: serde_json::Value| {
        let mut p = write_file_payload();
        p[field] = value;
        p
    };
    for (why, payload) in [
        ("part equal to parts", with("part", serde_json::json!(3))),
        ("no parts at all", {
            let mut p = with("parts", serde_json::json!(0));
            p["part"] = serde_json::json!(0);
            p
        }),
        (
            "an empty upload id",
            with("upload_id", serde_json::json!("")),
        ),
        (
            "an upload id that is not hex",
            with("upload_id", serde_json::json!("xyz")),
        ),
        (
            "an upload id in capitals",
            with("upload_id", serde_json::json!("0A1B")),
        ),
        (
            "an upload id over 64",
            with("upload_id", serde_json::json!("a".repeat(65))),
        ),
        (
            "a short hash",
            with("base_sha256", serde_json::json!("a".repeat(63))),
        ),
        (
            "a hash in capitals",
            with("base_sha256", serde_json::json!("A".repeat(64))),
        ),
        ("an empty nonce", with("nonce", serde_json::json!(""))),
    ] {
        let err = refused(payload);
        assert_eq!(err.reason(), RefusalReason::Malformed, "{why}: {err}");
    }
    assert!(parse(with("upload_id", serde_json::json!("a".repeat(64)))).is_ok());
    let surplus = refused(with("mode", serde_json::json!("append")));
    assert_eq!(surplus.reason(), RefusalReason::UnknownField);
    let mut absent = write_file_payload();
    absent.as_object_mut().unwrap().remove("base_sha256");
    assert_eq!(refused(absent).reason(), RefusalReason::MissingField);
}

// ---------------------------------------------------------------------------
// The nonce every signed action but `preview` must carry.

/// An empty nonce spends nothing, so a command carrying one would pass both
/// daemons' single-use checks and could be replayed for the whole freshness
/// window. Every signed action but `preview` therefore refuses it at parse,
/// as `Malformed`, which is a refusal that carries no nonce and spends none.
#[test]
fn every_signed_action_but_preview_refuses_an_empty_nonce() {
    for action in signed_payloads::SIGNED_ACTION_WORDS {
        let payload = signed_payloads::minimal(action);
        let parsed = parse(payload.clone())
            .unwrap_or_else(|err| panic!("the minimal {action} did not parse: {err}"));
        assert_eq!(parsed.name(), action);
        assert_eq!(parsed.nonce(), format!("n-{action}"));
        if action == "preview" {
            continue;
        }
        let mut empty = payload;
        empty["nonce"] = serde_json::json!("");
        let err = refused(empty);
        assert_eq!(
            err.reason(),
            RefusalReason::Malformed,
            "{action} with an empty nonce was refused under another reason: {err}"
        );
    }
}

/// `preview` is the exception: it mints a URL rather than acknowledging a
/// command, and an app that signs no nonce must still be able to request one.
#[test]
fn preview_still_parses_with_no_nonce_and_with_an_empty_one() {
    let mut absent = signed_payloads::minimal("preview");
    absent.as_object_mut().unwrap().remove("nonce");
    let SignedAction::Preview(preview) = parse(absent).expect("a preview with no nonce") else {
        panic!("parsed as the wrong action");
    };
    assert_eq!(preview.nonce, None);

    let mut empty = signed_payloads::minimal("preview");
    empty["nonce"] = serde_json::json!("");
    let action = parse(empty).expect("a preview with an empty nonce");
    assert_eq!(action.nonce(), "");
}
