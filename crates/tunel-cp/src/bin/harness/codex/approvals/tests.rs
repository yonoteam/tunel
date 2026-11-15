use super::*;

type JsonMutation = (&'static str, fn(&mut Value));

/// A fixed epoch, so an assertion can name the whole id it expects. The
/// production one is random per process; see [`request_key`].
const EPOCH: &str = "e0";

/// The id a card carries, from the id the server asked with. Tests name
/// the server's id and let this add the stamp, so the two never drift.
fn keyed(server_id: &str) -> String {
    format!("{EPOCH}.{server_id}")
}

#[test]
fn a_card_from_a_new_process_never_borrows_an_earlier_process_id() {
    // Codex numbers its server requests from 0 in every process, so a
    // pick-up re-issues 0 while the session's trace still holds the
    // *resolution* of the previous process's 0. Keyed by the bare number
    // the phone matches the new card to the old outcome, draws it as
    // already answered, and offers nothing to answer it with — while the
    // resident is genuinely still waiting. Two epochs here are two
    // processes; one wire id is what Codex actually re-issues.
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
    // The other half, and it is not implied by the first: the decision
    // comes back naming this id, so an id that varied per call would make
    // every answer unmatchable. Stable within a process, distinct across
    // one.
    let a = to_card(EPOCH, &json!(7), COMMAND_APPROVAL, &command_params());
    let b = to_card(EPOCH, &json!(7), COMMAND_APPROVAL, &command_params());
    assert_eq!(a.expect("a card").request_id, b.expect("a card").request_id);
}

#[test]
fn the_epoch_never_travels_back_to_the_server() {
    // The id going back has to be the one Codex is waiting on, in the type
    // it sent: a numeric id answered as a stamped string matches nothing,
    // and the turn would hang exactly as it does in the defect this
    // stamping exists to fix.
    // Posed with a *numeric* id, which is what Codex actually sends and
    // what the string-id helper cannot exercise.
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

/// The reply alone. Most of these tests are about where an answer lands
/// and not about what had nowhere to land, and the pair is awkward to read
/// at every call site.
fn to_reply(method: &str, decision: &Decision, input: &Value) -> Value {
    to_reply_reporting(method, decision, input).0
}
use crate::harness::HarnessSink;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;
use tunel_cp::adapter::CpToShim;

/// A writer that keeps what was written, so a test can read the half of
/// the conversation this side sent.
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

/// A session with an approvals handler installed and nothing on the other
/// end but a notebook.
///
/// Built here rather than borrowed from `session`'s own test module, which
/// is private to that file. The cost is this much duplication; the
/// alternative is widening a test seam across a module boundary for the
/// convenience of one file.
struct Harnessed {
    session: Arc<Session>,
    written: Recorder,
}

impl Harnessed {
    /// Everything this side sent, as `(method, body)`. A request or
    /// notification is named by its method; an answer to the server is
    /// named `reply`, since that is what it is.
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

    /// Forget the handshake, so a test reads only what it caused.
    fn forget_what_was_sent(&self) {
        self.written.0.lock().expect("recorder").clear();
    }

    /// Everything queued for the control plane, taken out of the queue.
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

    /// The operator's answer, arriving the way the control plane sends it.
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

/// A session with a thread and a turn running, which is the state an
/// approval request actually arrives in.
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

/// The app-server 0.163 shape recorded before this adapter learned it.
/// Tool parameters differ between the two captures; the approval envelope
/// around them does not.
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

/// A session holding one request the operator has been asked about.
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
    // The operator chose session-scoped only: a tap on a small screen must
    // not write a durable rule into their execpolicy.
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
    // Nor may they reach the card the operator reads: a proposed amendment
    // drawn on the screen where authority is granted reads as something
    // that is about to happen.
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
    // against the stored request. A shape invented here that does not
    // round-trip byte for byte is an offer that never matches, and an
    // allow that silently forgets it was session-scoped.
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
    // A device returning something else must not widen what the allow
    // means. The control plane drops an unmatched offer before it reaches
    // here, so this is the second line of the same rule.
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
    // The installed build sends no diff with this request — the change
    // itself is an item on the trace — so what the card can carry is the
    // access being asked for.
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
    // Absent rather than null: the granted profile's fields are optional,
    // and a null one is a different shape from one that was never there.
    assert!(
        reply["permissions"].get("network").is_none(),
        "a half nobody asked for was granted: {reply}"
    );
    assert_eq!(reply["scope"], "turn");
}

#[test]
fn a_permissions_request_offers_no_dont_ask_again() {
    // Its own scope field is the only thing that decides how long a grant
    // lasts, and this adapter always answers for the turn. An offer beside
    // that would be a button whose label the reply cannot honour.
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
    // The ids ride the request's `input` rather than widening the card,
    // whose wire bytes every device parses.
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
    // This module cannot withhold the answer: the resolved record is
    // written by the control plane and this side never sees it. What it
    // owes is the flag, in the request's own input, where the withholding
    // reads it.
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
    // The app renders from the card and cannot see the tool input, so a
    // question that wants a credential has to say so on the card or it is
    // drawn as an ordinary field that echoes what is typed into it.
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

    // And a question that did not ask for one is not marked, so the flag
    // means what it says rather than "this card came from Codex".
    let ordinary = to_card(EPOCH, &json!(13), USER_INPUT, &question_params()).expect("a card");
    let ApprovalCard::Question { questions } = &ordinary.card else {
        panic!("expected a question card, got {:?}", ordinary.card);
    };
    assert!(!questions[0].is_secret);
}

/// A card whose every question offers options can be sent back with a note
/// and nothing tapped: the operator saying "none of these" without tapping
/// something they do not mean.
///
/// The empty reply is not an answer to anything, and this shape has no way
/// to say "unanswered" other than by carrying no entry. Filing it would
/// deliver an empty string to a question the operator never chose from —
/// which the model reads as an answer, because every string in this map is
/// one.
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
    );
    assert_eq!(
        reply["answers"]["q1"]["answers"],
        json!([format!("{CODEX_NOTE_PREFIX}neither — keep what is there")])
    );
    // Nothing was chosen for the second question, and nothing is said
    // about it.
    assert_eq!(reply["answers"].get("q2"), None);
    // And nothing went missing: an answer nobody gave is not an answer
    // that could not be delivered.
    assert_eq!(undeliverable, vec![]);
}

/// The same on a card of one question, which takes the reply whole rather
/// than splitting it — a separate branch, and one that would file the
/// empty string just as readily.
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
    // A single question takes the answer as it was written: a sentence cut
    // at its commas arrives as several answers to one question.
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
    // The phone joins what was tapped into one string, because the answer
    // channel carries free text. This protocol wants a map keyed by
    // question id, so a card with two questions must not deliver both
    // answers to the first of them.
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

/// The card this round exists for: one question with options and one with
/// `options: null`, which is the free-text case. The operator's sentence
/// was typed for the second question, and it has a comma in it, which is
/// what an ordinary sentence has.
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

/// The shape the phone actually sends for that card: the tapped label and
/// the typed sentence joined into one string, in card order. Each half has
/// to come apart again at the right seam.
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

/// Where no question asked for text there is nowhere better to put words
/// that match no label, and the first question is where they went before
/// this protocol could pose one without options. Pinned so the routing
/// stays put for a card shape that predates the change; the words arrive
/// rejoined, which is the half of the rule that applies everywhere.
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

/// A malformed request the operator can still answer: three questions, and
/// the middle one carrying no `id`. Ids and positions are looked up against
/// each other, so a question missing from one list shifts every question
/// after it onto its neighbour's id — the operator taps the right button
/// and the model is told they chose something else.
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
    // The middle question has no slot to be answered in, and inventing one
    // would be worse than the drop: the schema is keyed by id.
    assert_eq!(
        reply["answers"].as_object().map(serde_json::Map::len),
        Some(2),
        "an answer was filed under an id nobody asked with"
    );
}

/// The same desync at the other lookup: the position of the question that
/// asked for words is also a position in the full list, and it was indexed
/// into the filtered one.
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

/// Three questions, and the shape a note box on a multi-question card
/// produces. The note is the operator's words about the whole card, and it
/// travels in its own field precisely so it is never one of the pieces
/// matched against option labels.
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

/// The requirement the separate field exists for, at its hardest: a note
/// whose words are *exactly* an option's label.
///
/// Carried inside `reply` this is indistinguishable from a tap — the reply
/// is split at `", "` and every piece is matched against the labels — so
/// the operator would be recorded as having chosen `SQLite` when they in
/// fact chose `Postgres` and wrote the other word as a remark. No other
/// test in this file reaches that, because every other one sends a note
/// that could not be mistaken for a choice.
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
    // What was tapped, and only what was tapped.
    assert_eq!(reply["answers"]["q2"]["answers"], json!(["Later"]));
    assert_eq!(reply["answers"]["q3"]["answers"], json!(["On"]));
    // The first question holds its own answer and then the note, marked as
    // one. `SQLite` is one of *its* options, so a note filed as a choice
    // would land here and read as the operator having picked both.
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

/// Where the note goes, and how honestly it is marked.
///
/// This response shape is a map from question id to that question's
/// answers and has no card-level slot, so the note rides inside an answer
/// list with a sentence saying what it is. That is a marking the model
/// reads, not a structure the server enforces — the assertion is on the
/// words for exactly that reason.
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
    // And the note's own commas did not become separate answers: it never
    // went through the split at all.
    assert_eq!(first.len(), 2, "{first:?}");
}

#[test]
fn a_card_answered_without_a_note_carries_no_note_marking_anywhere() {
    // The marking is a sentence the model reads, so a card nobody wrote a
    // note on must not carry one — otherwise every answer arrives with a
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
    // The drop is right — the schema is keyed by id and there is no other
    // address to invent — but a silent one leaves the control plane's own
    // record saying the request was resolved while part of what the
    // operator sent went nowhere.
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
    // Otherwise the record above would appear on every answered card and
    // mean nothing.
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
    // The response has no field for "nobody was there", so an expiry says
    // the only thing it can: no question came back with words. The words
    // themselves go to the model as a correction.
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
    // Nothing was answered on the operator's behalf: the server is still
    // blocked, which is what a card on a phone means.
    assert!(h.sent().is_empty(), "{:?}", h.sent());
}

#[test]
fn an_answer_goes_back_under_the_id_the_server_asked_with() {
    // `RequestId` is `string | number` on this protocol. A numeric id
    // answered as a string is an answer the server cannot match to
    // anything it is waiting on — and it would go on waiting.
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
    // The operator's thumb was already moving when the request was
    // withdrawn. Replying now would answer an id the server has moved on
    // from, and reporting success would tell the phone their tap landed.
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
    // The server hard-codes "rejected by user" on a decline and the turn
    // continues at once, so the correction goes out before this returns —
    // the window in which the model may choose a workaround is the whole
    // of the risk here.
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
    // When the model does act inside the window, the operator must be able
    // to see that it did rather than wonder. The control plane already
    // writes `approval_resolved` with outcome `expired`; what only this
    // side knows is that the decline reached the server and what followed.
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
    // The card's id is the protocol id rendered as a string, and the
    // withdrawal carries the protocol id. Rendering them differently would
    // leave the card on the phone with nothing anywhere saying why.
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
    // The failure being avoided is a Codex upgrade adding a method: the
    // turn blocks forever, no pending entry exists, and the expiry has
    // nothing to expire.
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
    // `questions` left in place: `delivery` alone decides.
    plain["item"]["delivery"] = Value::Null;
    h.session.on_notification("item/completed", plain);
    let mut no_questions = async_question_item("m2");
    no_questions["item"]["questions"] = json!([]);
    h.session.on_notification("item/completed", no_questions);
    assert!(carded(&h.drain()).is_empty());
}

#[test]
fn an_answer_to_an_async_question_reaches_the_model_as_words() {
    // Nothing on the server is waiting on this question, so there is no id
    // to reply to: the answer is the operator speaking, into the turn that
    // is running or into a new one.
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
    // The model was told at once that the question was accepted and has
    // carried on; there is no decline to correct and nothing waiting.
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
