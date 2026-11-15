//! which model this resident runs

use super::*;

/// The `HarnessModelState` messages in what the shim queued, as
/// `(reported, offered)`.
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
    // The launch argv is the only door a stored choice comes through: a
    // relaunch has no session to send a message into, and a `/model` line
    // injected as one would appear in the transcript on every pick-up.
    // Asserted on the resume as well, because the pick-up is the path that
    // runs unwatched.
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
    // This harness names its model once, in the reply that opens the
    // thread, and this file used to read that reply for its id alone — so
    // until now a Codex session had never named its model anywhere and its
    // row on the phone showed the folder and nothing else.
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
    // `hidden` is the harness saying a row is not a choice a person makes,
    // and the `id` is what a turn takes as `model` — `displayName` is prose
    // for a person and would be refused if it came back as a choice.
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
fn a_list_this_side_cannot_read_is_unreported_rather_than_empty() {
    // Reported-and-empty and never-reported are different facts, and the
    // control plane says a different sentence for each: the second is
    // answered by restarting the session and the first is not. An empty
    // `available` is the "never reported" of the two, so leaving the list
    // unset is what keeps a broken answer from reading as a session that
    // genuinely offers nothing.
    let s = a_session_with_no_running_turn("t-1");
    s.on_reply_to_model_list(json!({ "models": [] }));
    // Traces first: `drain_messages` takes everything queued, records
    // included, so asking it first would leave nothing for `drain_traces`
    // to find and the second assertion would fail on its own bookkeeping.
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
    // Deliberately unlike the Claude shim. Nothing is delivered into the
    // harness here — the model is a parameter of a request this side has
    // not made — so a `busy` would refuse an operation whose whole meaning
    // is that it takes effect later.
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

    // The words typed while that turn is running leave as `turn/steer`,
    // whose params carry no model at all — which is why the wait for a
    // switch to apply can outlast the next thing the operator says.
    s.steer_or_start("in the meantime").expect("sent");
    let (method, params) = s.last_request();
    assert_eq!(method, "turn/steer");
    assert!(params.get("model").is_none(), "{params}");

    // And the turn started after that one ends carries it.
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
    // The only confirmation this harness offers. It names its model in the
    // thread reply and says nothing whatever after a switch, so the turn it
    // accepted under the parameter is the whole of the evidence — a claim
    // about the harness, never a claim that the tap worked.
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
    // A refused `turn/start` never ran, so nothing about the switch is
    // confirmed and nothing about it is spent. Reporting it would claim a
    // turn that did not happen; dropping the choice would lose the
    // operator's tap to a request the server threw away.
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
