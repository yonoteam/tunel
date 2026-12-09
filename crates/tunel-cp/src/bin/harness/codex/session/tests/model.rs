//! The AI model a Codex resident runs, and switching it.

use super::*;

/// Returns the queued `HarnessModelState` messages as `(reported, offered)`.
fn model_states(messages: &[ShimToCp]) -> Vec<(Option<String>, Vec<String>)> {
    messages
        .iter()
        .filter_map(|msg| match msg {
            ShimToCp::HarnessModelState {
                harness_model,
                available,
                ..
            } => Some((harness_model.clone(), available.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_chosen_model_is_carried_into_the_thread_this_resident_opens() {
    // A stored choice reaches the harness only through the thread request's
    // parameters. A relaunch has no session to send a message into, and an
    // injected `/model` message would appear in the transcript on every
    // pick-up. The resume is asserted as well, because a pick-up runs with
    // no operator watching the launch.
    let (method, params) =
        thread_params(std::path::Path::new("/srv/p"), None, Some("gpt-5.6-terra"));
    assert_eq!(method, "thread/start");
    assert_eq!(params["model"], "gpt-5.6-terra");
    let (method, params) = thread_params(
        std::path::Path::new("/srv/p"),
        Some("t-7"),
        Some("gpt-5.6-terra"),
    );
    assert_eq!(method, "thread/resume");
    assert_eq!(params["model"], "gpt-5.6-terra");
    assert_eq!(params["threadId"], "t-7");
}

#[test]
fn the_model_the_thread_reply_names_reaches_the_control_plane() {
    // Codex names its model only once, in the reply that opens the thread.
    // If the shim reads only the thread id from that reply, the phone's row
    // for a Codex session shows the folder and no model name.
    let s = a_session();
    s.on_reply_to_thread_start(json!({
        "thread": { "id": "t-1" },
        "model": "gpt-5.6-sol",
    }));
    let states = model_states(&s.drain_messages());
    assert_eq!(
        states,
        vec![(Some("gpt-5.6-sol".to_string()), Vec::<String>::new())],
        "the thread reply's model was not reported"
    );
}

#[test]
fn a_model_this_harness_hides_is_never_offered_to_the_operator() {
    // A row with `hidden: true` is not offered as a choice. The `id` is the
    // value `turn/start` accepts as `model`. The `displayName` is text for a
    // person, and Codex would refuse it as a model.
    let s = a_session_with_no_running_turn("t-1");
    s.on_reply_to_model_list(json!({
        "data": [
            { "id": "gpt-5.6-sol", "displayName": "GPT-5.6-Sol", "hidden": false },
            { "id": "internal-eval", "displayName": "Internal", "hidden": true },
            { "id": "gpt-5.6-terra", "displayName": "GPT-5.6-Terra" },
        ]
    }));
    let states = model_states(&s.drain_messages());
    let (_, offered) = states.last().expect("a state was published");
    assert_eq!(
        offered,
        &vec!["gpt-5.6-sol".to_string(), "gpt-5.6-terra".to_string()],
        "the hidden row reached the operator, or a display name did"
    );
}

#[test]
fn codex_publishes_entries_equal_to_its_ids() {
    // A Codex model is named by its id on the phone, as before the names
    // existed, so each entry's id, label and resolved model are that id.
    let s = a_session_with_no_running_turn("t-1");
    s.on_reply_to_model_list(json!({
        "data": [
            { "id": "gpt-5.6-sol", "displayName": "GPT-5.6-Sol" },
            { "id": "gpt-5.6-terra", "displayName": "GPT-5.6-Terra" },
        ]
    }));
    let entries = s
        .drain_messages()
        .into_iter()
        .filter_map(|msg| match msg {
            ShimToCp::HarnessModelState { entries, .. } => Some(entries),
            _ => None,
        })
        .next_back()
        .expect("a state was published");
    let expected: Vec<proto::payload::HarnessModelEntry> = ["gpt-5.6-sol", "gpt-5.6-terra"]
        .iter()
        .map(|id| proto::payload::HarnessModelEntry {
            id: id.to_string(),
            label: id.to_string(),
            resolved: Some(id.to_string()),
        })
        .collect();
    assert_eq!(entries, expected);
}

#[test]
fn a_list_this_side_cannot_read_is_unreported_rather_than_empty() {
    // A list reported empty and a list never reported are different facts,
    // and the control plane shows a different sentence for each. Restarting
    // the session resolves the second and not the first. An unreadable
    // reply therefore leaves the list unset and records a trace, so a
    // malformed answer is not shown as a session that offers no models.
    let s = a_session_with_no_running_turn("t-1");
    s.on_reply_to_model_list(json!({ "models": [] }));
    // Traces are drained first. The method `drain_messages` removes everything queued,
    // trace records included, so calling it first would leave `drain_traces`
    // empty and fail the trace assertion for a reason unrelated to the shim.
    assert!(
        s.drain_traces()
            .iter()
            .any(|record| record["subtype"] == "harness_model_list_unreadable"),
        "an unreadable list went unremarked"
    );
    assert!(
        model_states(&s.drain_messages()).is_empty(),
        "an unreadable list was published as a list"
    );
}

#[test]
fn the_model_the_operator_chose_reaches_the_next_turn_this_side_starts() {
    let s = a_session_with_no_running_turn("t-1");
    s.deliver(&CpToShim::SetHarnessModel {
        harness_model: "gpt-5.6-terra".into(),
        nonce: "n-1".into(),
    })
    .expect("the instruction was handled");
    s.steer_or_start("carry on").expect("sent");
    let (method, params) = s.last_request();
    assert_eq!(method, "turn/start");
    assert_eq!(
        params["model"], "gpt-5.6-terra",
        "the turn ran on whatever the harness was already using: {params}"
    );
}

#[test]
fn a_switch_while_a_turn_is_running_is_taken_and_not_refused() {
    // The Claude shim refuses a switch during a turn and this shim does
    // not. Nothing is sent to the harness at the switch, because the model
    // is a parameter of a `turn/start` not yet sent, so a `busy` would
    // refuse an operation that by definition takes effect later.
    let s = a_session_with_a_running_turn("t-1", "turn-1");
    s.drain_messages();
    s.deliver(&CpToShim::SetHarnessModel {
        harness_model: "gpt-5.6-terra".into(),
        nonce: "n-1".into(),
    })
    .expect("the instruction was handled");
    let outcomes: Vec<(bool, bool)> = s
        .drain_messages()
        .iter()
        .filter_map(|msg| match msg {
            ShimToCp::HarnessModelOutcome {
                nonce, ok, busy, ..
            } if nonce == "n-1" => Some((*ok, *busy)),
            _ => None,
        })
        .collect();
    assert_eq!(
        outcomes,
        vec![(true, false)],
        "the switch was refused, or answered more than once"
    );

    // Text typed during the running turn is sent as `turn/steer`, whose
    // params carry no model, so the switch can apply later than the
    // operator's next message.
    s.steer_or_start("in the meantime").expect("sent");
    let (method, params) = s.last_request();
    assert_eq!(method, "turn/steer");
    assert!(params.get("model").is_none(), "{params}");
    // Operator text goes one message at a time, so the next waits for this
    // steer's answer.
    s.on_reply_to_last(json!({}));

    s.on_notification(
        "turn/completed",
        json!({ "threadId":"t-1", "turn": { "id": "turn-1" } }),
    );
    s.steer_or_start("now then").expect("sent");
    let (method, params) = s.last_request();
    assert_eq!(method, "turn/start");
    assert_eq!(params["model"], "gpt-5.6-terra", "{params}");
}

#[test]
fn a_turn_the_harness_accepted_under_the_new_model_is_reported_as_a_state() {
    // Codex names its model in the thread reply and sends nothing after a
    // switch. A turn accepted with the new `model` parameter is therefore
    // the only confirmation. The state reports that the harness took a turn
    // under that parameter, not that the operator's tap succeeded.
    let s = a_session_with_no_running_turn("t-1");
    s.on_reply_to_model_list(json!({ "data": [{ "id": "gpt-5.6-terra" }] }));
    s.deliver(&CpToShim::SetHarnessModel {
        harness_model: "gpt-5.6-terra".into(),
        nonce: "n-1".into(),
    })
    .expect("the instruction was handled");
    s.steer_or_start("carry on").expect("sent");
    s.drain_messages();

    s.on_reply_to_last(json!({ "turn": { "id": "turn-9" } }));
    let states = model_states(&s.drain_messages());
    assert_eq!(
        states,
        vec![(
            Some("gpt-5.6-terra".to_string()),
            vec!["gpt-5.6-terra".to_string()]
        )],
        "the accepted turn was not reported as the model this resident runs"
    );
}

#[test]
fn a_turn_the_harness_refused_leaves_the_choice_owed_a_turn() {
    // A refused `turn/start` never ran, so the switch is neither confirmed
    // nor cleared. Reporting it would claim a turn that did not happen.
    // Clearing the choice would discard the operator's tap along with the
    // refused request, so the next `turn/start` must still carry the model.
    let s = a_session_with_no_running_turn("t-1");
    s.deliver(&CpToShim::SetHarnessModel {
        harness_model: "gpt-5.6-terra".into(),
        nonce: "n-1".into(),
    })
    .expect("the instruction was handled");
    s.steer_or_start("carry on").expect("sent");
    s.drain_messages();

    s.on_reply_error(-32000, "no");
    assert!(
        model_states(&s.drain_messages()).is_empty(),
        "a refused turn was reported as a model this resident runs"
    );

    s.steer_or_start("try again").expect("sent");
    let (method, params) = s.last_request();
    assert_eq!(method, "turn/start");
    assert_eq!(
        params["model"], "gpt-5.6-terra",
        "the choice went missing with the request that failed: {params}"
    );
}
