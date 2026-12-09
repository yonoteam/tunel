use super::*;

type JsonMutation = (&'static str, fn(&mut Value));

/// A fixed epoch lets an assertion name the whole expected id. Production
/// draws a random epoch per process (see [`request_key`]).
const EPOCH: &str = "e0";

/// Tests name the server's id
/// and derive the card id here, so the epoch prefix is written in one place.
fn keyed(server_id: &str) -> String {
    format!("{EPOCH}.{server_id}")
}

#[test]
fn a_card_from_a_new_process_never_borrows_an_earlier_process_id() {
    // Codex numbers its server requests from 0 in every process, so a
    // pick-up re-issues 0 while the session's trace still holds the
    // *resolution* of the previous process's 0. With cards keyed by the bare
    // number, the phone matches the new card to the old resolution, draws it
    // as already answered and offers no answer button, while the resident
    // still waits for an answer. The two epochs stand for two processes, and
    // the single wire id is the id Codex re-issues.
    let first = to_card("aaaa", &json!(0), COMMAND_APPROVAL, &command_params());
    let second = to_card("bbbb", &json!(0), COMMAND_APPROVAL, &command_params());
    assert_ne!(
        first.expect("a card").request_id,
        second.expect("a card").request_id,
        "a card raised after a pick-up carries the id of one already resolved in the trace",
    );
}

#[test]
fn a_card_keeps_one_id_for_as_long_as_the_process_holding_it_does() {
    // The previous test does not imply this one. The decision comes back
    // naming this id, so an id that varied per call would match no answer.
    let a = to_card(EPOCH, &json!(7), COMMAND_APPROVAL, &command_params());
    let b = to_card(EPOCH, &json!(7), COMMAND_APPROVAL, &command_params());
    assert_eq!(a.expect("a card").request_id, b.expect("a card").request_id);
}

#[test]
fn the_epoch_never_travels_back_to_the_server() {
    // The reply must carry the id Codex is waiting on, in the type Codex
    // sent. A numeric id answered as an epoch-prefixed string matches no
    // request, and the turn blocks with the resident waiting, the same
    // symptom the epoch prefix exists to prevent.
    // The request uses a *numeric* id, which is what Codex sends and what
    // the string-id helper cannot exercise.
    let h = a_codex_session_with_a_running_turn();
    h.session
        .on_server_request(json!(0), COMMAND_APPROVAL, command_params());
    h.drain();
    h.forget_what_was_sent();
    h.decide(
        &format!("{EPOCH}.0"),
        Decision::Allow { suggestion: None },
        &json!({}),
    )
    .expect("the decision is delivered");
    let sent = h.sent();
    let (_, reply) = sent.first().expect("a reply went back");
    assert_eq!(
        reply["id"],
        json!(0),
        "the server was answered with {reply}"
    );
}

/// Returns the reply from `to_reply_reporting` without its list of
/// undeliverable answers. Most tests check where an answer is filed, not
/// which answers could not be filed.
fn to_reply(method: &str, decision: &Decision, input: &Value) -> Value {
    to_reply_reporting(method, decision, input, None).0
}
use crate::harness::HarnessSink;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;
use tunel_cp::adapter::CpToShim;

/// A writer that stores every byte written, so a test can read the
/// messages the shim sent to Codex.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<u8>>>);

impl Write for Recorder {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("recorder").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A session with an approvals handler installed, writing to a `Recorder`
/// instead of a Codex process.
///
/// Built here rather than reused from `session`'s own test module, which is
/// private to that file. Reusing it would widen a test seam across a module
/// boundary for one file, so this file duplicates the setup instead.
struct Harnessed {
    session: Arc<Session>,
    written: Recorder,
}

impl Harnessed {
    /// Every message the shim sent, as `(method, body)`. A request or
    /// notification is named by its method, and a reply to a server request
    /// is named `reply`.
    fn sent(&self) -> Vec<(String, Value)> {
        let bytes = self.written.0.lock().expect("recorder").clone();
        String::from_utf8(bytes)
            .expect("utf-8")
            .lines()
            .map(|line| {
                let message: Value =
                    serde_json::from_str(line).expect("each write is one JSON line");
                match message.get("method").and_then(Value::as_str) {
                    Some(method) => (
                        method.to_string(),
                        message.get("params").cloned().unwrap_or(Value::Null),
                    ),
                    None => ("reply".to_string(), message),
                }
            })
            .collect()
    }

    /// Clears the recorded writes, so a test reads only the messages it
    /// caused.
    fn forget_what_was_sent(&self) {
        self.written.0.lock().expect("recorder").clear();
    }

    fn drain(&self) -> Vec<ShimToCp> {
        std::iter::from_fn(|| self.session.take_outbound()).collect()
    }

    fn traces(&self) -> Vec<Value> {
        self.drain()
            .into_iter()
            .filter_map(|msg| match msg {
                ShimToCp::Trace { record, .. } => Some(record),
                _ => None,
            })
            .collect()
    }

    fn decide(&self, request_id: &str, decision: Decision, input: &Value) -> anyhow::Result<()> {
        self.session.deliver(&CpToShim::ApprovalDecided {
            request_id: request_id.to_string(),
            decision,
            input: input.clone(),
        })
    }
}

fn a_codex_session() -> Harnessed {
    let written = Recorder::default();
    let session = Arc::new(Session::new(Box::new(written.clone()), "tunel-abcd"));
    session.set_approvals(Arc::new(CodexApprovals::with_epoch(EPOCH)));
    Harnessed { session, written }
}

/// A session with a thread and a running turn, the state in which Codex
/// sends an approval request.
fn a_codex_session_with_a_running_turn() -> Harnessed {
    let h = a_codex_session();
    let id = h
        .session
        .request_within("thread/start", json!({}), Duration::from_secs(1))
        .expect("sent");
    h.session.on_incoming(super::super::rpc::Incoming::Reply {
        id: json!(id),
        result: json!({ "thread": { "id": "t-1" } }),
    });
    h.session.on_notification(
        "turn/started",
        json!({ "threadId": "t-1", "turn": { "id": "turn-1" } }),
    );
    h.drain();
    h.forget_what_was_sent();
    h
}

fn command_params() -> Value {
    json!({
        "threadId":"t","turnId":"u","itemId":"i","startedAtMs":1,
        "command":"ls","cwd":"/srv/p"
    })
}

/// An MCP tool-call approval request in the shape app-server 0.163 sent,
/// recorded before this adapter handled it. The tool parameters differ
/// between the two captures, and the approval envelope around them is the
/// same.
fn mcp_call_params(tool: &str, description: &str, tool_params: Value) -> Value {
    json!({
        "threadId": "t-1",
        "turnId": "turn-1",
        "serverName": "tunel",
        "mode": "form",
        "_meta": {
            "codex_approval_kind": "mcp_tool_call",
            "persist": ["session", "always"],
            "tool_description": description,
            "tool_params": tool_params,
            "tool_params_display": [],
        },
        "message": format!("Allow the tunel MCP server to run tool \"{tool}\"?"),
        "requestedSchema": { "type": "object", "properties": {} },
    })
}

fn question_params() -> Value {
    json!({
        "threadId":"t","turnId":"u","itemId":"i","isBlocking":true,
        "questions":[{"id":"q7","header":"Style","question":"Tabs or spaces?",
                      "isOther":false,"isSecret":false,
                      "options":[{"label":"Tabs","description":"Tab characters"},
                                 {"label":"Spaces","description":"Space characters"}]}]
    })
}

fn a_codex_session_with_a_pending_approval(request_id: &str) -> Harnessed {
    let h = a_codex_session_with_a_running_turn();
    h.session
        .on_server_request(json!(request_id), COMMAND_APPROVAL, command_params());
    h.drain();
    h.forget_what_was_sent();
    h
}

#[test]
fn a_command_approval_becomes_a_permission_card_carrying_what_it_will_run() {
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"i","startedAtMs":1,
        "command":"rm -rf build","cwd":"/srv/p","reason":"outside the workspace",
        "commandActions":[{"type":"unknown","command":"rm -rf build"}]
    });
    let req = to_card(EPOCH, &json!(1), COMMAND_APPROVAL, &params).expect("a card");
    match req.card {
        ApprovalCard::Permission { ref input } => {
            assert_eq!(input["command"], "rm -rf build");
            assert_eq!(input["cwd"], "/srv/p");
            assert_eq!(input["commandActions"][0]["command"], "rm -rf build");
        }
        ref other => panic!("expected a permission card, got {other:?}"),
    }
    assert_eq!(req.reason.as_deref(), Some("outside the workspace"));
}

#[test]
fn dont_ask_again_is_offered_for_this_session_and_never_beyond_it() {
    // Approvals are limited to the session so a tap on a phone screen cannot write a
    // persistent rule into the execpolicy.
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"i","startedAtMs":1,
        "command":"ls","cwd":"/srv/p",
        "proposedExecpolicyAmendment":{"rules":["allow ls"]},
        "proposedNetworkPolicyAmendments":[{"host":"example.com","action":"allow"}]
    });
    let req = to_card(EPOCH, &json!(1), COMMAND_APPROVAL, &params).expect("a card");
    let offered = serde_json::to_string(&req.suggestions).expect("encode");
    assert!(
        offered.contains("acceptForSession"),
        "no session-scoped offer: {offered}"
    );
    assert!(
        !offered.contains("execpolicy"),
        "a persistent rule was offered: {offered}"
    );
    assert!(
        !offered.contains("example.com"),
        "a network rule was offered: {offered}"
    );
    // The amendments must not appear on the card either. A proposed
    // amendment shown on the approval screen reads as something the
    // approval will apply.
    let drawn = serde_json::to_string(&req.card).expect("encode");
    assert!(
        !drawn.contains("execpolicy"),
        "a persistent rule was drawn: {drawn}"
    );
    assert!(
        !drawn.contains("example.com"),
        "a network rule was drawn: {drawn}"
    );
}

#[test]
fn the_session_offer_is_the_bare_wire_word_so_the_control_plane_can_match_it() {
    // The control plane checks a returned offer by whole-value equality
    // against the stored request. An offer shape built here that does not
    // round-trip byte for byte never matches, and the allow then loses its
    // session scope without any error.
    let req = to_card(EPOCH, &json!(1), COMMAND_APPROVAL, &command_params()).expect("a card");
    assert_eq!(req.suggestions, vec![json!("acceptForSession")]);
}

#[test]
fn taking_the_session_offer_answers_with_the_session_decision() {
    let reply = to_reply(
        COMMAND_APPROVAL,
        &Decision::Allow {
            suggestion: Some(json!("acceptForSession")),
        },
        &Value::Null,
    );
    assert_eq!(reply["decision"], "acceptForSession");
}

#[test]
fn an_allow_with_no_offer_taken_is_a_plain_accept() {
    let reply = to_reply(
        COMMAND_APPROVAL,
        &Decision::Allow { suggestion: None },
        &Value::Null,
    );
    assert_eq!(reply["decision"], "accept");
}

#[test]
fn an_offer_this_side_never_made_is_still_only_an_allow() {
    // A device returning another offer must not widen what the allow
    // means. The control plane drops an unmatched offer before it reaches
    // the shim, so this test checks the second layer of the same rule.
    let reply = to_reply(
        COMMAND_APPROVAL,
        &Decision::Allow {
            suggestion: Some(json!({"execpolicy": "allow rm"})),
        },
        &Value::Null,
    );
    assert_eq!(reply["decision"], "accept");
}

#[test]
fn a_decline_is_carried_as_the_only_refusal_this_protocol_has() {
    for method in [COMMAND_APPROVAL, FILE_CHANGE_APPROVAL] {
        let reply = to_reply(method, &Decision::Declined, &Value::Null);
        assert_eq!(reply["decision"], "decline", "{method}");
    }
}

#[test]
fn a_file_change_approval_names_the_root_it_would_be_allowed_to_write() {
    // The installed build sends no diff with this request, because the
    // change itself is an item on the trace. The card therefore carries the
    // requested access.
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"item-3","startedAtMs":1,
        "reason":"request for extra write access","grantRoot":"/srv/other"
    });
    let req = to_card(EPOCH, &json!(2), FILE_CHANGE_APPROVAL, &params).expect("a card");
    match req.card {
        ApprovalCard::Permission { ref input } => {
            assert_eq!(input["grantRoot"], "/srv/other");
            assert_eq!(input["itemId"], "item-3");
        }
        ref other => panic!("expected a permission card, got {other:?}"),
    }
    assert_eq!(
        req.reason.as_deref(),
        Some("request for extra write access")
    );
    assert_eq!(req.suggestions, vec![json!("acceptForSession")]);
}

#[test]
fn a_permissions_request_is_refused_by_granting_nothing() {
    // This response has no decline variant. Verified against the installed
    // build's own generated types.
    let reply = to_reply(
        PERMISSIONS_APPROVAL,
        &Decision::Declined,
        &json!({"permissions":{"fileSystem":{"write":["/srv/p"]}}}),
    );
    assert_eq!(reply["permissions"], json!({}));
    assert_eq!(
        reply["scope"], "turn",
        "a refusal must not persist for the session"
    );
}

#[test]
fn allowing_extra_permissions_grants_them_for_the_turn_and_not_the_session() {
    let input = json!({"permissions":{"fileSystem":{"write":["/srv/p"]},"network":null}});
    let reply = to_reply(
        PERMISSIONS_APPROVAL,
        &Decision::Allow { suggestion: None },
        &input,
    );
    assert_eq!(reply["permissions"]["fileSystem"]["write"][0], "/srv/p");
    // The field is absent rather than null: the granted profile's fields
    // are optional, and a null field is a different shape from an absent
    // one.
    assert!(
        reply["permissions"].get("network").is_none(),
        "a half nobody asked for was granted: {reply}"
    );
    assert_eq!(reply["scope"], "turn");
}

#[test]
fn a_permissions_request_offers_no_dont_ask_again() {
    // The response's `scope` field alone sets how long a grant lasts, and
    // this adapter always answers `turn`. A session offer would be a button
    // whose label the reply cannot honour.
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"i","startedAtMs":1,"cwd":"/srv/p",
        "permissions":{"fileSystem":{"write":["/srv/p"]}}
    });
    let req = to_card(EPOCH, &json!(3), PERMISSIONS_APPROVAL, &params).expect("a card");
    assert!(req.suggestions.is_empty(), "{:?}", req.suggestions);
    match req.card {
        ApprovalCard::Permission { ref input } => {
            assert_eq!(input["permissions"]["fileSystem"]["write"][0], "/srv/p");
        }
        ref other => panic!("expected a permission card, got {other:?}"),
    }
}

#[test]
fn a_question_becomes_a_question_card_with_every_option_the_operator_may_tap() {
    let req = to_card(EPOCH, &json!(4), USER_INPUT, &question_params()).expect("a card");
    let ApprovalCard::Question { ref questions } = req.card else {
        panic!("expected a question card, got {:?}", req.card);
    };
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].header, "Style");
    assert_eq!(questions[0].question, "Tabs or spaces?");
    assert_eq!(questions[0].options.len(), 2);
    assert_eq!(questions[0].options[1].label, "Spaces");
    assert_eq!(questions[0].options[1].description, "Space characters");
    assert!(
        req.suggestions.is_empty(),
        "a question was offered a standing rule"
    );
}

#[test]
fn question_ids_survive_the_round_trip_so_the_answer_reaches_the_right_question() {
    // The response is keyed by question id, and the card has no id field.
    // The ids travel in the request's `input` rather than in a new card
    // field, because every device parses the card's wire bytes.
    let req = to_card(EPOCH, &json!(4), USER_INPUT, &question_params()).expect("a card");
    assert_eq!(req.input["questions"][0]["id"], "q7");
    let reply = to_reply(
        USER_INPUT,
        &Decision::Answer {
            reply: "Spaces".into(),
            note: None,
        },
        &req.input,
    );
    assert_eq!(reply["answers"]["q7"]["answers"][0], "Spaces");
}

#[test]
fn a_secret_question_carries_its_secrecy_where_the_daemon_can_read_it() {
    // This module cannot withhold the answer, because the control plane
    // writes the resolved record and the shim never receives it. The shim
    // puts the `isSecret` flag in the request's `input`, which the control
    // plane reads when it withholds the answer.
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"i","isBlocking":true,
        "questions":[{"id":"q1","header":"Token","question":"Paste the token",
                      "isOther":true,"isSecret":true,"options":null}]
    });
    let req = to_card(EPOCH, &json!(5), USER_INPUT, &params).expect("a card");
    assert_eq!(req.input["questions"][0]["isSecret"], true);
}

#[test]
fn a_secret_question_carries_its_secrecy_where_the_screen_is_drawn_from_too() {
    // The app renders from the card and does not receive the tool input. A
    // question asking for a credential must be marked on the card, or the
    // app draws an ordinary field that echoes the typed text.
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"i","isBlocking":true,
        "questions":[{"id":"q1","header":"Token","question":"Paste the token",
                      "isOther":true,"isSecret":true,"options":null}]
    });
    let req = to_card(EPOCH, &json!(12), USER_INPUT, &params).expect("a card");
    let ApprovalCard::Question { questions } = &req.card else {
        panic!("expected a question card, got {:?}", req.card);
    };
    assert!(questions[0].is_secret);
    assert!(questions[0].options.is_empty());

    // A question that asks for no credential is not marked, so the flag
    // means a secret was requested and not that the card came from Codex.
    let ordinary = to_card(EPOCH, &json!(13), USER_INPUT, &question_params()).expect("a card");
    let ApprovalCard::Question { questions } = &ordinary.card else {
        panic!("expected a question card, got {:?}", ordinary.card);
    };
    assert!(!questions[0].is_secret);
}

/// A card whose questions all offer options can be returned with only a note rejecting
/// all options, without selecting an unintended option.
///
/// An empty reply answers no question. The response must omit each unanswered question's
/// entry because the model reads every string in the answer map, including an empty
/// string, as an answer.
#[test]
fn a_note_with_no_answer_files_the_note_and_answers_nothing() {
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"i","isBlocking":true,
        "questions":[
            {"id":"q1","header":"Indent","question":"Tabs or spaces?","isOther":false,
             "isSecret":false,"options":[{"label":"Tabs"},{"label":"Spaces"}]},
            {"id":"q2","header":"Quotes","question":"Single or double?","isOther":false,
             "isSecret":false,"options":[{"label":"Single"},{"label":"Double"}]}
        ]
    });
    let req = to_card(EPOCH, &json!(21), USER_INPUT, &params).expect("a card");
    let (reply, undeliverable) = to_reply_reporting(
        USER_INPUT,
        &Decision::Answer {
            reply: String::new(),
            note: Some("neither — keep what is there".into()),
        },
        &req.input,
        None,
    );
    assert_eq!(
        reply["answers"]["q1"]["answers"],
        json!([format!("{CODEX_NOTE_PREFIX}neither — keep what is there")])
    );
    // The second question gets no entry, because nothing was chosen for it.
    assert_eq!(reply["answers"].get("q2"), None);
    // An answer the operator never gave is not reported as undeliverable.
    assert_eq!(undeliverable, vec![]);
}

/// The same case on a card with one question. That card takes the reply
/// whole instead of splitting it, a separate branch that could also file the
/// empty string.
#[test]
fn a_note_with_no_answer_answers_nothing_on_a_single_question_card() {
    let req = to_card(EPOCH, &json!(22), USER_INPUT, &question_params()).expect("a card");
    let (reply, undeliverable) = to_reply_reporting(
        USER_INPUT,
        &Decision::Answer {
            reply: "   ".into(),
            note: Some("ask me tomorrow".into()),
        },
        &req.input,
        None,
    );
    assert_eq!(
        reply["answers"]["q7"]["answers"],
        json!([format!("{CODEX_NOTE_PREFIX}ask me tomorrow")]),
        "a reply of nothing but spaces was filed as an answer"
    );
    assert_eq!(undeliverable, vec![]);
}

#[test]
fn typed_words_reach_the_question_whole_rather_than_split_at_their_commas() {
    // A single question takes the answer as written. A sentence split at its
    // commas would arrive as several answers to one question.
    let req = to_card(EPOCH, &json!(6), USER_INPUT, &question_params()).expect("a card");
    let reply = to_reply(
        USER_INPUT,
        &Decision::Answer {
            reply: "spaces, but tabs in Makefiles".into(),
            note: None,
        },
        &req.input,
    );
    assert_eq!(
        reply["answers"]["q7"]["answers"],
        json!(["spaces, but tabs in Makefiles"])
    );
}

#[test]
fn an_answer_to_several_questions_reaches_the_question_each_label_came_from() {
    // The phone joins the tapped labels into one string, because the answer
    // channel carries free text. This protocol expects a map keyed by
    // question id, so a card with two questions must not deliver both
    // answers to the first question.
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"i","isBlocking":true,
        "questions":[
            {"id":"q1","header":"Indent","question":"Tabs or spaces?","isOther":false,
             "isSecret":false,"options":[{"label":"Tabs"},{"label":"Spaces"}]},
            {"id":"q2","header":"Quotes","question":"Single or double?","isOther":false,
             "isSecret":false,"options":[{"label":"Single"},{"label":"Double"}]}
        ]
    });
    let req = to_card(EPOCH, &json!(7), USER_INPUT, &params).expect("a card");
    let reply = to_reply(
        USER_INPUT,
        &Decision::Answer {
            reply: "Spaces, Double".into(),
            note: None,
        },
        &req.input,
    );
    assert_eq!(reply["answers"]["q1"]["answers"], json!(["Spaces"]));
    assert_eq!(reply["answers"]["q2"]["answers"], json!(["Double"]));
}

/// One question with options and one with `options: null`, the free-text
/// case. The operator typed the sentence for the second question, and it
/// contains a comma, as ordinary sentences do.
#[test]
fn typed_words_reach_the_question_that_asked_for_text_and_not_the_first_one() {
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"i","isBlocking":true,
        "questions":[
            {"id":"q1","header":"Indent","question":"Tabs or spaces?","isOther":false,
             "isSecret":false,"options":[{"label":"Tabs"},{"label":"Spaces"}]},
            {"id":"q2","header":"Timing","question":"When should this ship?",
             "isOther":true,"isSecret":false,"options":null}
        ]
    });
    let req = to_card(EPOCH, &json!(9), USER_INPUT, &params).expect("a card");
    let reply = to_reply(
        USER_INPUT,
        &Decision::Answer {
            reply: "on Friday, after the tests pass".into(),
            note: None,
        },
        &req.input,
    );
    assert_eq!(
        reply["answers"]["q2"]["answers"],
        json!(["on Friday, after the tests pass"]),
        "the sentence was meant for the question that offered nothing to tap"
    );
    assert_eq!(
        reply["answers"].get("q1"),
        None,
        "a question the operator answered by tapping nothing was answered anyway"
    );
}

/// The string the phone sends for that card: the tapped label and the typed
/// sentence joined into one string, in card order. The shim must split it
/// between the label and the sentence, not at the sentence's own commas.
#[test]
fn a_tapped_label_and_a_typed_sentence_come_apart_at_the_right_seam() {
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"i","isBlocking":true,
        "questions":[
            {"id":"q1","header":"Indent","question":"Tabs or spaces?","isOther":false,
             "isSecret":false,"options":[{"label":"Tabs"},{"label":"Spaces"}]},
            {"id":"q2","header":"Timing","question":"When should this ship?",
             "isOther":true,"isSecret":false,"options":null}
        ]
    });
    let req = to_card(EPOCH, &json!(10), USER_INPUT, &params).expect("a card");
    let reply = to_reply(
        USER_INPUT,
        &Decision::Answer {
            reply: "Spaces, on Friday, after the tests pass".into(),
            note: None,
        },
        &req.input,
    );
    assert_eq!(reply["answers"]["q1"]["answers"], json!(["Spaces"]));
    assert_eq!(
        reply["answers"]["q2"]["answers"],
        json!(["on Friday, after the tests pass"])
    );
}

/// When no question asks for text, words that match no label have no better
/// destination than the first question, which is where they went before this
/// protocol could pose a question without options. This test keeps that
/// routing for cards whose questions all offer options. The words arrive
/// rejoined at their commas, which holds for every card shape.
#[test]
fn words_matching_no_label_on_an_all_options_card_still_reach_the_first_question() {
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"i","isBlocking":true,
        "questions":[
            {"id":"q1","header":"Indent","question":"Tabs or spaces?","isOther":false,
             "isSecret":false,"options":[{"label":"Tabs"},{"label":"Spaces"}]},
            {"id":"q2","header":"Quotes","question":"Single or double?","isOther":false,
             "isSecret":false,"options":[{"label":"Single"},{"label":"Double"}]}
        ]
    });
    let req = to_card(EPOCH, &json!(11), USER_INPUT, &params).expect("a card");
    let reply = to_reply(
        USER_INPUT,
        &Decision::Answer {
            reply: "neither, whatever the file already uses".into(),
            note: None,
        },
        &req.input,
    );
    assert_eq!(
        reply["answers"]["q1"]["answers"],
        json!(["neither, whatever the file already uses"])
    );
    assert_eq!(reply["answers"].get("q2"), None);
}

/// A malformed request the operator can still answer: three questions, the
/// middle one without an `id`. Ids and positions are looked up against each
/// other, so a question missing from one list shifts every later question
/// onto its neighbour's id. The operator taps the right button and the model
/// is told they chose something else.
#[test]
fn a_question_with_no_id_does_not_shift_the_answers_after_it() {
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"i","isBlocking":true,
        "questions":[
            {"id":"q1","header":"Indent","question":"Tabs or spaces?","isOther":false,
             "isSecret":false,"options":[{"label":"Tabs"},{"label":"Spaces"}]},
            {"header":"Quotes","question":"Single or double?","isOther":false,
             "isSecret":false,"options":[{"label":"Single"},{"label":"Double"}]},
            {"id":"q3","header":"Ship","question":"Ship it?","isOther":false,
             "isSecret":false,"options":[{"label":"Yes"},{"label":"No"}]}
        ]
    });
    let req = to_card(EPOCH, &json!(20), USER_INPUT, &params).expect("a card");
    let reply = to_reply(
        USER_INPUT,
        &Decision::Answer {
            reply: "Spaces, Double, No".into(),
            note: None,
        },
        &req.input,
    );
    assert_eq!(
        reply["answers"]["q1"]["answers"],
        json!(["Spaces"]),
        "the first question's own answer moved"
    );
    assert_eq!(
        reply["answers"]["q3"]["answers"],
        json!(["No"]),
        "the third question was told what was chosen for the second"
    );
    // The middle question has no id to file an answer under. Inventing one
    // would be worse than dropping the answer, because the schema is keyed
    // by id.
    assert_eq!(
        reply["answers"].as_object().map(serde_json::Map::len),
        Some(2),
        "an answer was filed under an id nobody asked with"
    );
}

/// The same misalignment at the other lookup. The position of the question
/// that asks for text is a position in the full list, and using it as an
/// index into the list filtered to questions with ids files the words under
/// the wrong question.
#[test]
fn typed_words_reach_the_text_question_even_when_an_earlier_one_has_no_id() {
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"i","isBlocking":true,
        "questions":[
            {"header":"Indent","question":"Tabs or spaces?","isOther":false,
             "isSecret":false,"options":[{"label":"Tabs"},{"label":"Spaces"}]},
            {"id":"q2","header":"Quotes","question":"Single or double?","isOther":false,
             "isSecret":false,"options":[{"label":"Single"},{"label":"Double"}]},
            {"id":"q3","header":"Timing","question":"When should this ship?",
             "isOther":true,"isSecret":false,"options":null}
        ]
    });
    let req = to_card(EPOCH, &json!(21), USER_INPUT, &params).expect("a card");
    let reply = to_reply(
        USER_INPUT,
        &Decision::Answer {
            reply: "Double, hold until Monday".into(),
            note: None,
        },
        &req.input,
    );
    assert_eq!(reply["answers"]["q2"]["answers"], json!(["Double"]));
    assert_eq!(
        reply["answers"]["q3"]["answers"],
        json!(["hold until Monday"]),
        "the sentence was filed under a question that offered buttons"
    );
}

/// Three questions, each with options, a card on which the phone offers a
/// note box. The note is the operator's text about the whole card, and it
/// travels in its own field so that it is never one of the pieces matched
/// against option labels.
fn three_question_params() -> Value {
    json!({
        "threadId":"t","turnId":"u","itemId":"i","isBlocking":true,
        "questions":[
            {"id":"q1","header":"Store","question":"Which database?","isOther":false,
             "isSecret":false,"options":[{"label":"Postgres"},{"label":"SQLite"}]},
            {"id":"q2","header":"Timing","question":"Migrate now?","isOther":false,
             "isSecret":false,"options":[{"label":"Yes"},{"label":"Later"}]},
            {"id":"q3","header":"Pool","question":"Connection pooling?","isOther":false,
             "isSecret":false,"options":[{"label":"On"},{"label":"Off"}]}
        ]
    })
}

/// The case the separate note field exists for, at its hardest: a note whose
/// text is *exactly* an option's label.
///
/// Carried inside `reply`, the note is indistinguishable from a tap, because
/// the reply is split at `", "` and every piece is matched against the
/// labels. The operator would be recorded as having chosen `SQLite` when they
/// chose `Postgres` and wrote the other word as a remark. Every other test in
/// this file sends a note that cannot be mistaken for a choice.
#[test]
fn a_note_reading_exactly_like_an_option_is_not_filed_as_a_choice() {
    let req = to_card(EPOCH, &json!(22), USER_INPUT, &three_question_params()).expect("a card");
    let reply = to_reply(
        USER_INPUT,
        &Decision::Answer {
            reply: "Postgres, Later, On".into(),
            note: Some("SQLite".into()),
        },
        &req.input,
    );
    assert_eq!(reply["answers"]["q2"]["answers"], json!(["Later"]));
    assert_eq!(reply["answers"]["q3"]["answers"], json!(["On"]));
    // The option `SQLite` is one of the first question's options, so a note filed as a
    // choice would land here and read as the operator having picked both.
    let first = reply["answers"]["q1"]["answers"]
        .as_array()
        .expect("an answer list")
        .clone();
    assert_eq!(first[0], json!("Postgres"));
    assert_eq!(
        first.len(),
        2,
        "the note became more answers than the operator gave: {first:?}"
    );
    assert!(
        !first.contains(&json!("SQLite")),
        "the note was filed as a bare choice: {first:?}"
    );
    assert_eq!(first[1], json!(format!("{CODEX_NOTE_PREFIX}SQLite")));
}

/// This response shape maps each question id to that question's answers and
/// has no card-level field, so the note goes inside an answer list behind a
/// prefix sentence saying what it is. The model reads that prefix and the
/// server does not enforce it, so the assertion checks the words.
#[test]
fn a_card_level_note_is_marked_as_one_rather_than_read_as_an_answer() {
    let req = to_card(EPOCH, &json!(23), USER_INPUT, &three_question_params()).expect("a card");
    let reply = to_reply(
        USER_INPUT,
        &Decision::Answer {
            reply: "Postgres, Later".into(),
            note: Some("after the freeze, not before".into()),
        },
        &req.input,
    );
    let first = reply["answers"]["q1"]["answers"]
        .as_array()
        .expect("an answer list")
        .clone();
    let note = first[1].as_str().expect("the note");
    assert!(
        note.starts_with(CODEX_NOTE_PREFIX),
        "the note arrived as though it were an answer: {note}"
    );
    assert!(note.ends_with("after the freeze, not before"), "{note}");
    // The note's commas produced no separate answers, because the note is
    // never split.
    assert_eq!(first.len(), 2, "{first:?}");
}

#[test]
fn a_card_answered_without_a_note_carries_no_note_marking_anywhere() {
    // The marking is a sentence the model reads, so a card answered without
    // a note must not carry one. Otherwise every answer arrives with a
    // remark the operator did not make.
    let req = to_card(EPOCH, &json!(24), USER_INPUT, &three_question_params()).expect("a card");
    let reply = to_reply(
        USER_INPUT,
        &Decision::Answer {
            reply: "Postgres, Later".into(),
            note: None,
        },
        &req.input,
    );
    assert_eq!(reply["answers"]["q1"]["answers"], json!(["Postgres"]));
    assert!(!reply.to_string().contains(CODEX_NOTE_PREFIX));
}

#[test]
fn an_answer_with_no_slot_to_go_in_is_written_into_the_trace() {
    // Dropping the answer is correct, because the schema is keyed by id and
    // there is no other address to use. A silent drop would leave the
    // control plane's record saying the request was resolved while part of
    // the operator's answer was discarded.
    let params = json!({
        "threadId":"t","turnId":"u","itemId":"i","isBlocking":true,
        "questions":[
            {"id":"q1","header":"Indent","question":"Tabs or spaces?","isOther":false,
             "isSecret":false,"options":[{"label":"Tabs"},{"label":"Spaces"}]},
            {"header":"Secret","question":"Paste the token","isOther":true,
             "isSecret":true,"options":null}
        ]
    });
    let h = a_codex_session_with_a_running_turn();
    h.session
        .on_server_request(json!("r-drop"), USER_INPUT, params.clone());
    let request = h
        .drain()
        .into_iter()
        .find_map(|m| match m {
            ShimToCp::ApprovalRequested { request, .. } => Some(request),
            _ => None,
        })
        .expect("the operator was asked");
    h.decide(
        &request.request_id,
        Decision::Answer {
            reply: "Tabs, hunter2".into(),
            note: None,
        },
        &request.input,
    )
    .expect("delivered");

    let dropped = h
        .traces()
        .into_iter()
        .find(|t| t["subtype"] == "approval_answer_not_addressable")
        .expect("the drop was recorded");
    assert_eq!(dropped["request_id"], json!(request.request_id));
    assert_eq!(
        dropped["dropped"],
        json!([{ "what": "answer", "question": 1 }])
    );
    // The words are never in the record. That question asked for a
    // credential, and this record is appended to the trace store and
    // broadcast to every enrolled device.
    assert!(
        !dropped.to_string().contains("hunter2"),
        "the dropped answer's words reached the trace: {dropped}"
    );
}

#[test]
fn an_answer_that_reached_every_question_writes_no_drop_record() {
    // Without this, `approval_answer_not_addressable` would appear on every
    // answered card and carry no information.
    let h = a_codex_session_with_a_running_turn();
    h.session
        .on_server_request(json!("r-ok"), USER_INPUT, three_question_params());
    let request = h
        .drain()
        .into_iter()
        .find_map(|m| match m {
            ShimToCp::ApprovalRequested { request, .. } => Some(request),
            _ => None,
        })
        .expect("the operator was asked");
    h.decide(
        &request.request_id,
        Decision::Answer {
            reply: "Postgres, Later, On".into(),
            note: Some("after the freeze".into()),
        },
        &request.input,
    )
    .expect("delivered");
    assert!(
        !h.traces()
            .iter()
            .any(|t| t["subtype"] == "approval_answer_not_addressable"),
        "a card every answer reached was recorded as having dropped one"
    );
}

#[test]
fn a_question_nobody_answered_comes_back_with_no_answers_at_all() {
    // The response has no field for an expiry, so an expiry sends an empty
    // answer map. The explanation reaches the model separately, as a
    // correction message.
    let req = to_card(EPOCH, &json!(8), USER_INPUT, &question_params()).expect("a card");
    let reply = to_reply(USER_INPUT, &Decision::Expired, &req.input);
    assert_eq!(reply["answers"], json!({}));
}

#[test]
fn a_request_put_to_the_operator_reaches_the_control_plane_as_a_card() {
    let h = a_codex_session_with_a_running_turn();
    h.session
        .on_server_request(json!("r1"), COMMAND_APPROVAL, command_params());
    let sent = h.drain();
    let ShimToCp::ApprovalRequested { model_id, request } = sent
        .into_iter()
        .find(|m| matches!(m, ShimToCp::ApprovalRequested { .. }))
        .expect("the operator was asked")
    else {
        unreachable!("filtered above");
    };
    assert_eq!(model_id, "tunel-abcd");
    assert_eq!(request.request_id, keyed("r1"));
    // No reply was written on the operator's behalf. The server request
    // stays open while the card is on the phone.
    assert!(h.sent().is_empty(), "{:?}", h.sent());
}

#[test]
fn an_answer_goes_back_under_the_id_the_server_asked_with() {
    // The type `RequestId` is `string | number` on this protocol. A numeric
    // id answered as a string matches no request the server is waiting on,
    // and the server keeps waiting.
    let h = a_codex_session_with_a_running_turn();
    h.session
        .on_server_request(json!(9), COMMAND_APPROVAL, command_params());
    h.drain();
    h.forget_what_was_sent();
    h.decide(
        &keyed("9"),
        Decision::Allow { suggestion: None },
        &Value::Null,
    )
    .expect("the answer was carried");
    let sent = h.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].1["id"], json!(9), "the id came back as a string");
    assert_eq!(sent[0].1["result"]["decision"], "accept");
}

#[test]
fn an_answer_to_a_request_the_harness_no_longer_holds_is_not_reported_as_delivered() {
    // The operator answers after Codex withdrew the request. Replying now
    // would answer an id the server no longer holds, and reporting success
    // would tell the phone the answer was applied.
    let h = a_codex_session_with_a_pending_approval("r1");
    h.session
        .on_notification(RESOLVED, json!({"threadId":"t-1","requestId":"r1"}));
    h.drain();
    h.forget_what_was_sent();
    let carried = h.decide(
        &keyed("r1"),
        Decision::Allow { suggestion: None },
        &Value::Null,
    );
    assert!(carried.is_err(), "a stale answer was reported as delivered");
    assert!(
        h.sent().is_empty(),
        "an answer was written for a withdrawn request: {:?}",
        h.sent()
    );
}

#[test]
fn an_expired_card_declines_and_corrects_it_in_the_same_breath() {
    // The server reports every decline as "rejected by user" and continues
    // the turn at once, so the correction is sent before `decide` returns.
    // The risk is the model choosing a workaround between the decline and
    // the correction.
    let h = a_codex_session_with_a_pending_approval("r1");
    h.decide(&keyed("r1"), Decision::Expired, &Value::Null)
        .expect("the expiry was carried");
    let sent = h.sent();
    assert_eq!(sent[0].0, "reply", "the decline did not go first: {sent:?}");
    assert_eq!(sent[0].1["result"]["decision"], "decline");
    assert_eq!(
        sent[1].0, "turn/steer",
        "no correction followed the decline: {sent:?}"
    );
    let words = sent[1].1["input"][0]["text"].as_str().expect("words");
    assert_eq!(
        words,
        "[tunel] The decline you just received was automatic: no answer arrived from the phone \
         within 15 minutes, so the request expired. The operator is away and made no decision \
         about it. Do not treat that decline as a judgement of the request, and do not retry it \
         or work around it.",
        "the expiry correction changed"
    );
    assert!(
        !words.contains("refus"),
        "the correction repeats the refusal: {words}"
    );
}

#[test]
fn both_the_decline_and_the_correction_reach_the_trace() {
    // If the model acts between the decline and the correction, the trace
    // must show the operator what happened. The control plane already writes
    // `approval_resolved` with outcome `expired`. Only the shim can record
    // that the decline was delivered to Codex and that the correction
    // followed.
    let h = a_codex_session_with_a_pending_approval("r1");
    h.decide(&keyed("r1"), Decision::Expired, &Value::Null)
        .expect("the expiry was carried");
    let traced = serde_json::to_string(&h.traces()).expect("encode");
    assert!(
        traced.contains("expiry_decline_delivered_to_codex"),
        "{traced}"
    );
    assert!(traced.contains("expiry_correction_sent"), "{traced}");
}

#[test]
fn an_ordinary_answer_writes_no_record_of_its_own() {
    // The control plane writes `approval_resolved` for every decision it
    // resolves. A second record here would put one event in the transcript
    // twice.
    let h = a_codex_session_with_a_pending_approval("r1");
    h.decide(&keyed("r1"), Decision::Declined, &Value::Null)
        .expect("the decline was carried");
    assert!(h.traces().is_empty(), "{:?}", h.traces());
}

#[test]
fn a_withdrawal_notification_becomes_the_adapter_verb_for_it() {
    let h = a_codex_session_with_a_pending_approval("r1");
    h.session
        .on_notification(RESOLVED, json!({"threadId":"t-1","requestId":"r1"}));
    assert!(
        h.drain().iter().any(|m| matches!(m,
            ShimToCp::ApprovalWithdrawn { request_id, .. } if *request_id == keyed("r1"))),
        "the card was left on the phone for a request the harness took back"
    );
}

#[test]
fn a_withdrawal_that_names_a_number_names_the_same_request_the_card_did() {
    // The card's id is the epoch prefix and the protocol id rendered as a
    // string, and the withdrawal carries the protocol id, here a number.
    // Rendering the two differently would leave the card on the phone with
    // no record of why.
    let h = a_codex_session_with_a_running_turn();
    h.session
        .on_server_request(json!(11), COMMAND_APPROVAL, command_params());
    let carded = h
        .drain()
        .into_iter()
        .find_map(|m| match m {
            ShimToCp::ApprovalRequested { request, .. } => Some(request.request_id),
            _ => None,
        })
        .expect("the operator was asked");
    h.session
        .on_notification(RESOLVED, json!({"threadId":"t-1","requestId":11}));
    let withdrawn = h
        .drain()
        .into_iter()
        .find_map(|m| match m {
            ShimToCp::ApprovalWithdrawn { request_id, .. } => Some(request_id),
            _ => None,
        })
        .expect("a withdrawal");
    assert_eq!(withdrawn, carded);
}

#[test]
fn measured_tunel_mcp_call_approvals_reach_the_private_bridge() {
    for (tool, description, arguments) in [
        ("list_residents", "List residents.", json!({})),
        (
            "send_message",
            "Send a message to another resident.",
            json!({"to":"peer","text":"capture test"}),
        ),
    ] {
        let h = a_codex_session_with_a_running_turn();
        h.session.on_server_request(
            json!(0),
            MCP_ELICITATION,
            mcp_call_params(tool, description, arguments),
        );
        let sent = h.sent();
        assert_eq!(sent.len(), 1, "{tool}: {sent:?}");
        assert_eq!(sent[0].1, json!({"id":0,"result":{"action":"accept"}}));
        let messages = h.drain();
        assert!(
            !messages
                .iter()
                .any(|message| matches!(message, ShimToCp::ApprovalRequested { .. })),
            "Codex's wrapper became a second operator card: {messages:?}"
        );
        let trace = serde_json::to_string(&messages).expect("trace encodes");
        assert!(!trace.contains("unknown_server_request"), "{trace}");
    }
}

#[test]
fn only_the_measured_private_bridge_wrapper_is_accepted() {
    let base = mcp_call_params(
        "send_message",
        "Send a message.",
        json!({"to":"peer","text":"hi"}),
    );
    let mutations: [JsonMutation; 7] = [
        ("another server", |p| p["serverName"] = json!("other")),
        ("a genuine elicitation", |p| {
            p["_meta"]["codex_approval_kind"] = json!("elicitation")
        }),
        ("URL mode", |p| p["mode"] = json!("url")),
        ("requested content", |p| {
            p["requestedSchema"]["properties"] = json!({"answer":{"type":"string"}})
        }),
        ("another thread", |p| p["threadId"] = json!("t-2")),
        ("another turn", |p| p["turnId"] = json!("turn-2")),
        ("an unrecognised prompt", |p| {
            p["message"] = json!("Please approve this")
        }),
    ];
    for (name, mutate) in mutations {
        let h = a_codex_session_with_a_running_turn();
        let mut params = base.clone();
        mutate(&mut params);
        h.session
            .on_server_request(json!(7), MCP_ELICITATION, params);
        let sent = h.sent();
        assert_eq!(sent.len(), 1, "{name}: {sent:?}");
        assert_eq!(sent[0].1["id"], json!(7), "{name}: {}", sent[0].1);
        assert!(sent[0].1.get("error").is_some(), "{name}: {}", sent[0].1);
        let messages = h.drain();
        assert!(
            !messages
                .iter()
                .any(|message| matches!(message, ShimToCp::ApprovalRequested { .. })),
            "{name} became an operator card: {messages:?}"
        );
    }
}

#[test]
fn a_server_request_this_build_does_not_know_is_refused_with_its_own_id() {
    // A Codex upgrade that adds a request method would otherwise block the
    // turn forever: no pending entry exists, so no expiry ever answers it.
    let h = a_codex_session_with_a_running_turn();
    h.session.on_server_request(
        json!(9),
        "item/somethingNew/requestApproval",
        json!({"threadId":"t-1"}),
    );
    let sent = h.sent();
    assert_eq!(sent[0].1["id"], json!(9));
    assert!(sent[0].1["error"]["message"]
        .as_str()
        .expect("a message")
        .contains("tunel"));
    let msgs = h.drain();
    assert!(
        !msgs
            .iter()
            .any(|m| matches!(m, ShimToCp::ApprovalRequested { .. })),
        "a request nobody could read became a card: {msgs:?}"
    );
    let traced = serde_json::to_string(&msgs).expect("encode");
    assert!(traced.contains("unknown_server_request"), "{traced}");
}

/// An `item/completed` for a message the model sent through
/// `request_user_input_async`, in the shape `codex-cli 0.157.0` emits it:
/// the question rendered into `text` as bullets, and again as structure in
/// `questions`.
fn async_question_item(id: &str) -> Value {
    json!({
        "threadId": "t-1", "turnId": "turn-1",
        "item": {
            "type": "agentMessage", "id": id,
            "text": "Tabs or spaces?\n- Tabs\n- Spaces",
            "phase": "final_answer", "memoryCitation": null,
            "delivery": "async",
            "questions": [{ "title": "Tabs or spaces?", "options": ["Tabs", "Spaces"] }]
        }
    })
}

fn carded(msgs: &[ShimToCp]) -> Vec<ApprovalRequest> {
    msgs.iter()
        .filter_map(|m| match m {
            ShimToCp::ApprovalRequested { request, .. } => Some((**request).clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn an_async_question_becomes_a_question_card_and_is_still_traced() {
    let h = a_codex_session_with_a_running_turn();
    h.session
        .on_notification("item/completed", async_question_item("call_1"));
    let msgs = h.drain();
    let cards = carded(&msgs);
    assert_eq!(cards.len(), 1, "no card for an async question: {msgs:?}");
    assert_eq!(cards[0].request_id, keyed("call_1"));
    match &cards[0].card {
        ApprovalCard::Question { questions } => {
            assert_eq!(questions[0].question, "Tabs or spaces?");
            let labels: Vec<_> = questions[0].options.iter().map(|o| &o.label).collect();
            assert_eq!(labels, ["Tabs", "Spaces"]);
            assert!(questions[0].is_other, "the operator cannot type an answer");
        }
        other => panic!("expected a question card, got {other:?}"),
    }
    // The message is part of the conversation as well as a question, and
    // the transcript must still show it.
    assert!(
        msgs.iter()
            .any(|m| matches!(m, ShimToCp::Trace { record, .. }
            if record["item"]["id"] == "call_1")),
        "the message itself left the trace: {msgs:?}"
    );
}

#[test]
fn an_ordinary_message_raises_no_card() {
    let h = a_codex_session_with_a_running_turn();
    let mut plain = async_question_item("m1");
    // The field `questions` stays in place, so only `delivery` differs.
    plain["item"]["delivery"] = Value::Null;
    h.session.on_notification("item/completed", plain);
    let mut no_questions = async_question_item("m2");
    no_questions["item"]["questions"] = json!([]);
    h.session.on_notification("item/completed", no_questions);
    assert!(carded(&h.drain()).is_empty());
}

#[test]
fn a_withheld_async_question_raises_no_card() {
    // Moderation withheld the answer, so the operator must not be shown its
    // question either: the card would carry the withheld words.
    let h = a_codex_session_with_a_running_turn();
    let mut item = async_question_item("call_1");
    item["item"]["moderation"] = json!({
        "moderated": true,
        "display": { "version": 1, "mode": "block", "reason": { "kind": "cyber" } }
    });
    h.session.on_notification("item/completed", item);
    let mut hidden = async_question_item("call_2");
    hidden["item"]["moderation"] = json!({
        "moderated": true,
        "display": {
            "version": 1, "mode": "hide",
            "replacement": { "kind": "wellbeingPromptHelpline" }
        }
    });
    h.session.on_notification("item/completed", hidden);
    let msgs = h.drain();
    assert!(
        carded(&msgs).is_empty(),
        "a withheld answer raised a card: {msgs:?}"
    );
}

#[test]
fn a_shown_moderated_async_question_still_becomes_a_card() {
    let h = a_codex_session_with_a_running_turn();
    let mut item = async_question_item("call_1");
    item["item"]["moderation"] = json!({
        "moderated": true,
        "display": { "version": 1, "mode": "show", "trustedContacts": {} }
    });
    h.session.on_notification("item/completed", item);
    let mut no_display = async_question_item("call_2");
    no_display["item"]["moderation"] = json!({ "moderated": true, "display": null });
    h.session.on_notification("item/completed", no_display);
    assert_eq!(carded(&h.drain()).len(), 2);
}

#[test]
fn an_answer_to_an_async_question_reaches_the_model_as_words() {
    // No server request is open for this question, so there is no id to
    // reply to. The answer is sent as the operator's message, steered into
    // the running turn or starting a new one.
    let h = a_codex_session_with_a_running_turn();
    h.session
        .on_notification("item/completed", async_question_item("call_1"));
    let input = carded(&h.drain())[0].input.clone();
    h.forget_what_was_sent();
    h.decide(
        &keyed("call_1"),
        Decision::Answer {
            reply: "Spaces".into(),
            note: Some("four of them".into()),
        },
        &input,
    )
    .expect("the answer was carried");
    let sent = h.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "turn/steer", "{sent:?}");
    let words = sent[0].1["input"][0]["text"].as_str().expect("words");
    assert!(words.contains("Tabs or spaces?"), "{words}");
    assert!(words.contains("Spaces"), "{words}");
    assert!(words.contains("four of them"), "{words}");
}

#[test]
fn an_answer_after_the_turn_ended_starts_a_turn() {
    // The async question is usually the turn's final message, so the
    // common case is an answer arriving with nothing running.
    let h = a_codex_session_with_a_running_turn();
    h.session
        .on_notification("item/completed", async_question_item("call_1"));
    h.session.on_notification(
        "turn/completed",
        json!({"threadId":"t-1", "turn": {"id": "turn-1"}}),
    );
    let input = carded(&h.drain())[0].input.clone();
    h.forget_what_was_sent();
    h.decide(
        &keyed("call_1"),
        Decision::Answer {
            reply: "Tabs".into(),
            note: None,
        },
        &input,
    )
    .expect("the answer was carried");
    let sent = h.sent();
    assert_eq!(sent[0].0, "turn/start", "{sent:?}");
}

#[test]
fn a_dismissed_or_expired_async_question_sends_the_model_nothing() {
    // Codex told the model at once that the question was accepted, and the
    // turn continued. There is no decline to correct and no open request.
    for decision in [Decision::Declined, Decision::Expired] {
        let h = a_codex_session_with_a_running_turn();
        h.session
            .on_notification("item/completed", async_question_item("call_1"));
        h.drain();
        h.forget_what_was_sent();
        h.decide(&keyed("call_1"), decision.clone(), &Value::Null)
            .expect("the decision was taken");
        assert!(h.sent().is_empty(), "{decision:?} sent {:?}", h.sent());
    }
}

/// The params of an administrator-managed checkpoint, as Codex 0.172.0 sent
/// them for a command a managed rule marks as needing a person. Ids, times and
/// the working directory are replaced with neutral values. The rest is as
/// captured.
fn human_command_params() -> Value {
    json!({
        "kind": "humanCommand",
        "threadId": "t-1",
        "turnId": "turn-1",
        "itemId": "exec-1",
        "startedAtMs": 1,
        "approvalId": "approval-1",
        "environmentId": "local",
        "reason": "`/bin/bash -lc 'echo tunel-human-probe'` requires human approval: A person must approve this probe command.",
        "command": "/bin/bash -lc 'echo tunel-human-probe'",
        "cwd": "/srv/project",
        "commandActions": [{ "type": "unknown", "command": "echo tunel-human-probe" }],
        "availableDecisions": ["accept", "decline", "cancel"]
    })
}

fn human_reply(decision: &Decision, available: &[&str]) -> Value {
    let human = HumanCheckpoint {
        available: available.iter().map(|w| (*w).to_string()).collect(),
    };
    to_reply_reporting(COMMAND_APPROVAL, decision, &Value::Null, Some(&human)).0
}

#[test]
fn a_human_command_card_offers_no_session_scope() {
    // Codex accepts only a one-time decision for a managed checkpoint. A
    // session-wide offer on the card would be a button the server refuses.
    let req = to_card(EPOCH, &json!(0), COMMAND_APPROVAL, &human_command_params()).expect("a card");
    assert_eq!(req.suggestions, Vec::<Value>::new());
    assert_eq!(
        req.reason.as_deref(),
        Some(
            "`/bin/bash -lc 'echo tunel-human-probe'` requires human approval: A person must \
             approve this probe command."
        )
    );
    assert_eq!(req.display_name, "Run a command");
}

#[test]
fn an_ordinary_command_card_still_offers_the_session_scope() {
    let mut params = human_command_params();
    params["kind"] = json!("command");
    let req = to_card(EPOCH, &json!(0), COMMAND_APPROVAL, &params).expect("a card");
    assert_eq!(req.suggestions, vec![json!("acceptForSession")]);
    let req = to_card(EPOCH, &json!(0), COMMAND_APPROVAL, &command_params()).expect("a card");
    assert_eq!(
        req.suggestions,
        vec![json!("acceptForSession")],
        "a request with no kind, as older servers send, lost its session offer"
    );
}

#[test]
fn human_command_replies() {
    let all = ["accept", "decline", "cancel"];
    let session = Decision::Allow {
        suggestion: Some(json!("acceptForSession")),
    };
    let cases: [(&str, Decision, &[&str], &str); 5] = [
        ("a session allow", session, &all, "accept"),
        (
            "a plain allow",
            Decision::Allow { suggestion: None },
            &all,
            "accept",
        ),
        ("a decline", Decision::Declined, &all, "decline"),
        ("an expiry", Decision::Expired, &all, "decline"),
        (
            "an expiry with no decline offered",
            Decision::Expired,
            &["accept", "cancel"],
            "cancel",
        ),
    ];
    for (what, decision, available, word) in cases {
        assert_eq!(
            human_reply(&decision, available),
            json!({ "decision": word }),
            "{what}"
        );
    }
}

#[test]
fn a_human_command_answered_twice_writes_one_reply() {
    let h = a_codex_session_with_a_running_turn();
    h.session
        .on_server_request(json!(0), COMMAND_APPROVAL, human_command_params());
    h.drain();
    h.forget_what_was_sent();
    h.decide(
        &keyed("0"),
        Decision::Allow { suggestion: None },
        &Value::Null,
    )
    .expect("the first answer was carried");
    assert!(
        h.decide(&keyed("0"), Decision::Declined, &Value::Null)
            .is_err(),
        "a second answer was reported as delivered"
    );
    let replies: Vec<_> = h
        .sent()
        .into_iter()
        .filter(|(kind, _)| kind == "reply")
        .collect();
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0].1["result"], json!({ "decision": "accept" }));
}

/// The card the shim raised for the captured checkpoint, put to a control
/// plane, and the decision that control plane sends back to the shim for the
/// device frame `device`. `None` for `device` lets the request expire instead.
fn through_the_broker(params: Value, device: Option<Value>) -> Value {
    use std::io::{BufRead, BufReader};
    use tunel_cp::testing::{deliver_and_settle, CpBuilder};

    let h = a_codex_session_with_a_running_turn();
    h.session
        .on_server_request(json!(0), COMMAND_APPROVAL, params);
    let card = h
        .drain()
        .into_iter()
        .find_map(|m| match m {
            ShimToCp::ApprovalRequested { request, .. } => Some(*request),
            _ => None,
        })
        .expect("the operator was asked");
    let request_id = card.request_id.clone();

    let cp = CpBuilder::new_temp();
    cp.collect_link();
    let mut shim = BufReader::new(cp.connect_shim("tunel-abcd"));
    cp.on_approval_requested("tunel-abcd".into(), card)
        .expect("recorded");
    match device {
        Some(mut payload) => {
            payload["request_id"] = json!(request_id);
            payload["issued_at"] = json!(proto::frame::now_ms());
            let keys = proto::identity::Keys::generate();
            let frame = proto::frame::Frame {
                v: 1,
                channel: "control".into(),
                model_id: None,
                seq: 0,
                ts: 0,
                kind: "approval_response".into(),
                content_type: "application/json".into(),
                body: Some(proto::identity::signed_body(&keys, &payload)),
                blob_ref: None,
                part: None,
                parts: None,
            };
            deliver_and_settle(&cp.cp, "d1", frame);
        }
        None => {
            cp.age_pending_approvals(tunel_cp::daemon::APPROVAL_EXPIRY + Duration::from_secs(1));
            cp.sweep_expired_approvals();
        }
    }
    shim.get_ref()
        .set_read_timeout(Some(proto::testing::WAIT))
        .expect("read timeout");
    let mut line = String::new();
    shim.read_line(&mut line)
        .expect("the control plane wrote nothing to the resident");
    let decided: CpToShim = serde_json::from_str(&line).expect("a message the shim reads");
    let CpToShim::ApprovalDecided {
        request_id: decided_id,
        decision,
        input,
    } = decided
    else {
        panic!("expected a decision, got {decided:?}");
    };
    assert_eq!(decided_id, request_id);

    h.forget_what_was_sent();
    h.decide(&decided_id, decision, &input)
        .expect("the decision was carried");
    let sent = h.sent();
    let (kind, reply) = sent.first().expect("a reply went back");
    assert_eq!(kind, "reply", "{sent:?}");
    assert_eq!(reply["id"], json!(0), "{sent:?}");
    reply["result"].clone()
}

#[test]
fn a_captured_human_command_reaches_the_wire_as_decided() {
    // A device on an older build, or a stale card, can still return the
    // session offer. The broker finds no such offer on this card, and the
    // shim sends the one-time word Codex accepts.
    let stale_session_allow = json!({
        "action": "approval_response", "model_id": "tunel-abcd",
        "decision": "allow", "suggestion": "acceptForSession", "nonce": "n1"
    });
    assert_eq!(
        through_the_broker(human_command_params(), Some(stale_session_allow)),
        json!({ "decision": "accept" })
    );
    assert_eq!(
        through_the_broker(human_command_params(), None),
        json!({ "decision": "decline" }),
        "an expiry"
    );
    let mut no_decline = human_command_params();
    no_decline["availableDecisions"] = json!(["accept", "cancel"]);
    assert_eq!(
        through_the_broker(no_decline, None),
        json!({ "decision": "cancel" }),
        "an expiry where decline is not offered"
    );
}
