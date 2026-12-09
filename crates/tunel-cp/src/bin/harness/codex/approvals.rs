//! Codex server requests that a person answers: the harness blocks on the
//! request, the shim turns it into a card, and the decision is turned back
//! into the reply the server expects.
//!
//! Four methods reach a phone, and every other server request is refused with
//! an error naming its id. That refusal is why this module selects the methods
//! it accepts rather than passing everything through: a Codex release that
//! adds a request kind would otherwise block a turn on a question nobody can
//! see, with no pending entry for `APPROVAL_EXPIRY` to release.
//!
//! **A JSON-RPC error reply lets the turn continue (measured on 27 August
//! 2026).** Each refusal depends on this. If a Codex release changes it, the
//! refusal strategy must be replaced.
//!
//! Approval scope and expiry follow these constraints:
//!
//! - **"Don't ask again" is limited to the session.** The offer sent to the
//!   phone is the bare wire word `acceptForSession`. The amendments this
//!   protocol also proposes, an execpolicy rule and a network policy rule, are
//!   never offered. A tap on a small screen may grant an allowance for as long
//!   as this resident runs, but may not write a durable rule into the
//!   operator's configuration, which the unit mounts read-only for the same
//!   reason.
//! - **An expiry sends a decline and then a correction.** This protocol has no
//!   answer meaning "nobody was there": the server records a decline as
//!   `rejected by user`, and the turn continues at once. So the decline is
//!   sent, and the message saying the operator was away follows immediately,
//!   before the decision handler returns, because the model may choose a
//!   workaround as soon as the decline arrives. Both events are traced, so if
//!   the model acts in that interval the operator can see it.
//!
//! `mcpServer/elicitation/request` has two meanings. An MCP server may ask the
//! operator for form input, which this client does not advertise and refuses
//! by default. Codex 0.163 also uses the same method for its *own* per-call
//! approval before invoking any MCP tool. Tunel accepts that second kind only
//! for the MCP server it injected itself: the private bridge is the authority
//! boundary and separately exposes and authorizes each resident tool. Asking
//! the phone to approve the wrapper would duplicate Tunel's own cards, and
//! refusing it would make every coordinator tool fail before it reaches the
//! bridge. The distinction and the accepted
//! response were measured against the production app-server path on 4 November 2026.
//!
//! `attestation/generate` depends on a capability the handshake declares
//! false, and `item/tool/call` depends on client-provided tools, of which this
//! client offers none. If either arrives anyway, the default refusal applies.

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde_json::{json, Value};
use tunel_cp::adapter::ShimToCp;
use tunel_cp::approval::{
    ApprovalCard, ApprovalOption, ApprovalQuestion, ApprovalRequest, Decision,
};

use super::session::{Approvals, Handled, Session};

/// A command the resident wants to run outside what its sandbox allows.
const COMMAND_APPROVAL: &str = "item/commandExecution/requestApproval";
/// A write the resident wants to make outside what its sandbox allows.
const FILE_CHANGE_APPROVAL: &str = "item/fileChange/requestApproval";
/// A question the model is asking the operator, with options to pick from.
const USER_INPUT: &str = "item/tool/requestUserInput";
/// A broader permission profile the resident is asking to be granted.
const PERMISSIONS_APPROVAL: &str = "item/permissions/requestApproval";
/// Codex's app-server asks its client whether a configured MCP call may run.
const MCP_ELICITATION: &str = "mcpServer/elicitation/request";
/// The server no longer needs an answer to a request it made.
const RESOLVED: &str = "serverRequest/resolved";
/// A question the model *sent* rather than asked: the message it wrote through
/// `request_user_input_async`, recognised on `item/completed`.
///
/// Not a method on the wire. It is the name an outstanding entry is stored
/// under, and the method a trace record about one carries, because the server
/// made no request: the tool returned `accepted` as soon as it was called and
/// the turn continued. From `codex-cli 0.153` the model's instructions direct
/// it to this tool rather than `item/tool/requestUserInput`. Without this
/// handling, each such question reached the phone as a bulleted message and
/// never as a card (measured on `0.157.0`, 4 October 2026).
const ASYNC_QUESTION: &str = "agentMessage/asyncQuestions";

/// The one "don't ask again" offer this adapter carries to a phone.
///
/// A bare string, not an object: `CommandExecutionApprovalDecision` is a union
/// of string and object variants, and this is one of the strings. The control
/// plane matches the offer a device returns against the stored request by
/// whole-value equality, so a reshaped offer would never match. The allow
/// would then lose its session scope, and the only symptom would be the same
/// question being asked again.
const SESSION_OFFER: &str = "acceptForSession";

/// The decision word that lets one command or one write proceed.
const ACCEPT: &str = "accept";
/// The decision word that stops it. This protocol has no other refusal, so an
/// expiry and a decline reach the server as the same word, which is why
/// `EXPIRY_CORRECTION` exists.
const DECLINE: &str = "decline";
/// The decision word that refuses and also interrupts the turn.
const CANCEL: &str = "cancel";

/// The `kind` of a command approval that an administrator's managed rule
/// holds for a person.
///
/// Codex accepts only a one-time decision for it: `accept`, `decline` or
/// `cancel`, never `acceptForSession` or an amendment. It is sent only to a
/// client that declared `requiredHumanApproval` at `initialize`.
const HUMAN_COMMAND: &str = "humanCommand";

/// Whether this is Codex's measured approval wrapper around a call to the
/// private Tunel MCP bridge, rather than an MCP server's own elicitation.
///
/// `app_server_args` injects the bridge under the exact name `tunel`. The
/// bridge still validates the tool name, argument schema and resident
/// authority, and this answer only lets Codex reach it. The empty requested
/// schema is required: a genuine elicitation asks the client to provide
/// content, and must still reach the default refusal rather than be answered
/// as if the operator had supplied it.
fn is_tunel_mcp_call_approval(session: &Session, method: &str, params: &Value) -> bool {
    if method != MCP_ELICITATION
        || params["serverName"] != "tunel"
        || params["mode"] != "form"
        || params["_meta"]["codex_approval_kind"] != "mcp_tool_call"
        || !params["_meta"]["tool_params"].is_object()
        || !params["_meta"]["tool_description"].is_string()
        || params["requestedSchema"]["type"] != "object"
        || !params["requestedSchema"]["properties"]
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
    {
        return false;
    }
    let Some(message) = params["message"].as_str() else {
        return false;
    };
    if !message.starts_with("Allow the tunel MCP server to run tool \"")
        || !message.ends_with("\"?")
    {
        return false;
    }
    session.thread_id().as_deref() == params["threadId"].as_str()
        && session.active_turn_id().as_deref() == params["turnId"].as_str()
}

/// The scope of a granted permission profile.
///
/// `turn` and never `session`: a tap on a phone may let a resident past its
/// sandbox for the current work, and a profile that outlived the turn would be
/// a lasting widening granted by a tap on a small screen.
const TURN_SCOPE: &str = "turn";

/// The words that follow an expiry's decline.
///
/// The server records a decline as `rejected by user`, which an expiry is
/// not: nobody rejected anything, because the operator was away. A model that
/// confuses the two retries what it was told not to do, or works around a
/// refusal that was never given. So this message states what happened, and
/// deliberately does not restate the refusal.
const EXPIRY_CORRECTION: &str = "[tunel] The decline you just received was automatic: no answer arrived from the phone within 15 minutes, so the request expired. The operator is away and made no decision about it. Do not treat that decline as a judgement of the request, and do not retry it or work around it.";

/// One request this shim put to the operator, and how to answer it.
///
/// The id is kept exactly as it arrived. `RequestId` is `string | number` in
/// this protocol, and the server cannot match a numeric id answered as a
/// string to any request it is waiting on.
#[derive(Debug, Clone)]
struct Outstanding {
    id: Value,
    method: String,
    /// Present only for a managed checkpoint, whose replies are restricted.
    human: Option<HumanCheckpoint>,
}

/// A command approval of kind `humanCommand`, and the decision words the
/// server listed for it in `availableDecisions`.
#[derive(Debug, Clone, PartialEq)]
struct HumanCheckpoint {
    available: Vec<String>,
}

impl HumanCheckpoint {
    fn of(method: &str, params: &Value) -> Option<Self> {
        if method != COMMAND_APPROVAL || params["kind"] != HUMAN_COMMAND {
            return None;
        }
        let available = params["availableDecisions"]
            .as_array()
            .map(|words| {
                words
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Some(Self { available })
    }

    /// The refusal word: `decline` when the server offers it, otherwise
    /// `cancel` when that is offered. A server that lists neither, or no list
    /// at all, gets `decline`, the word its schema always accepts here.
    fn refusal(&self) -> &'static str {
        let offers = |word: &str| self.available.iter().any(|w| w == word);
        if !offers(DECLINE) && offers(CANCEL) {
            CANCEL
        } else {
            DECLINE
        }
    }
}

/// tunel's id for a request, derived from the protocol's id and prefixed with
/// the epoch of the process that raised it.
///
/// tunel identifies a request by a string everywhere (the pending store, the
/// signed frame a phone sends back, the trace record), and this protocol
/// identifies it by a string *or* a number. The number is rendered as a
/// string. The original is kept in [`Outstanding`], because the rendering is
/// one-way and the answer must use the original type.
///
/// **The epoch separates the ids of two processes, and it is required.**
/// Codex numbers its server requests with a counter that starts at 0 in every
/// process, so a pick-up reissues 0, 1, 2 while the session's trace, which
/// outlives any one process, still holds the *resolutions* of the previous
/// process's 0, 1, 2. Keyed by the bare number, a new card would match an old
/// resolution: the phone draws it as already answered with no control to
/// answer it, while the resident is still waiting. The request then expires
/// and writes another resolution under the same id, so the next pick-up
/// starts with the same collision. With the epoch, every id is unique to the
/// process that created it, so the collision cannot occur.
fn request_key(epoch: &str, id: &Value) -> String {
    let rendered = match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    format!("{epoch}.{rendered}")
}

/// The value under `key`, or `None` when the server sent `null`, which this
/// protocol does for most optional fields rather than omitting them.
fn present<'a>(params: &'a Value, key: &str) -> Option<&'a Value> {
    params.get(key).filter(|v| !v.is_null())
}

fn text(params: &Value, key: &str) -> Option<String> {
    present(params, key)
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// A projection rather than the params as they arrived, because the card is
/// the screen on which a person grants authority, and it should show only
/// fields chosen for it. `threadId` and `turnId` are deliberately dropped:
/// they identify the conversation the operator is already viewing and are
/// irrelevant to the decision.
fn projected(params: &Value, keys: &[&str]) -> Value {
    let mut input = serde_json::Map::new();
    for key in keys {
        if let Some(value) = present(params, key) {
            input.insert((*key).to_string(), value.clone());
        }
    }
    Value::Object(input)
}

/// Every question in a user-input request, as the phone's card draws them.
///
/// The ids are deliberately *not* here: nothing on the screen is drawn from
/// them, and they are carried in `ApprovalRequest.input` instead (see
/// [`to_card`]). Secrecy is on the card because the screen is drawn from the
/// card: a question whose answer must not echo needs a non-echoing field, and
/// the app cannot read the tool input. The flag serializes only when true, so
/// a device on an older build reads unchanged bytes for every question that is
/// not secret.
///
/// The card's flag does not decide what is withheld. Withholding reads the
/// request's own input, and this projection is only for drawing.
fn questions_of(params: &Value) -> Vec<ApprovalQuestion> {
    params
        .get("questions")
        .and_then(Value::as_array)
        .map(|questions| {
            questions
                .iter()
                .filter_map(|q| {
                    Some(ApprovalQuestion {
                        header: q
                            .get("header")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        question: q.get("question")?.as_str()?.to_string(),
                        // A question in this protocol has no multi-select
                        // flag. Its answer is a list only so a client that
                        // offers "other" can send free text beside a label.
                        multi_select: false,
                        // The server's flag for "the operator may type
                        // something else". Measured: a real request carried it
                        // true on every question, beside three non-empty
                        // options (27 August 2026).
                        is_other: q.get("isOther").and_then(Value::as_bool).unwrap_or(false),
                        is_secret: q.get("isSecret").and_then(Value::as_bool).unwrap_or(false),
                        options: q
                            .get("options")
                            .and_then(Value::as_array)
                            .map(|options| {
                                options
                                    .iter()
                                    .filter_map(|o| {
                                        Some(ApprovalOption {
                                            label: o.get("label")?.as_str()?.to_string(),
                                            description: o
                                                .get("description")
                                                .and_then(Value::as_str)
                                                .unwrap_or_default()
                                                .to_string(),
                                        })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A server request as a card for the operator, or `None` if its method is not
/// one of the four this build can put to a person.
///
/// `input` comes back with the operator's decision, so it carries what the
/// reply needs. For a question that is the questions themselves, ids and
/// `isSecret` included, because the control plane reads secrecy from there
/// when it decides whether an answer may be written into the trace. The shim
/// never writes that record, so it can only pass the flag through.
pub fn to_card(epoch: &str, id: &Value, method: &str, params: &Value) -> Option<ApprovalRequest> {
    let request_id = request_key(epoch, id);
    let reason = text(params, "reason");
    let tool_use_id = text(params, "itemId");
    match method {
        COMMAND_APPROVAL => {
            let input = projected(params, &["command", "cwd", "commandActions"]);
            // A managed checkpoint takes only a one-time decision, so its card
            // offers Allow and Decline and no session scope.
            let suggestions = if HumanCheckpoint::of(method, params).is_some() {
                Vec::new()
            } else {
                vec![json!(SESSION_OFFER)]
            };
            Some(ApprovalRequest {
                request_id,
                tool_use_id,
                tool_name: "commandExecution".into(),
                display_name: "Run a command".into(),
                description: None,
                reason,
                card: ApprovalCard::Permission {
                    input: input.clone(),
                },
                suggestions,
                input,
            })
        }
        FILE_CHANGE_APPROVAL => {
            // The installed build's params carry no diff. The change arrives as
            // a `fileChange` item in the trace beside this card, and the
            // request asks for write access. `grantRoot` is the directory the
            // access would cover, which appears nowhere else.
            let input = projected(params, &["grantRoot", "itemId"]);
            Some(ApprovalRequest {
                request_id,
                tool_use_id,
                tool_name: "fileChange".into(),
                display_name: "Write outside the workspace".into(),
                description: None,
                reason,
                card: ApprovalCard::Permission {
                    input: input.clone(),
                },
                suggestions: vec![json!(SESSION_OFFER)],
                input,
            })
        }
        USER_INPUT => {
            let questions = questions_of(params);
            let input = projected(params, &["questions"]);
            Some(ApprovalRequest {
                request_id,
                tool_use_id,
                tool_name: "requestUserInput".into(),
                display_name: "A question".into(),
                description: None,
                reason,
                // A request with no readable question still becomes a card
                // showing what arrived. Otherwise it would be refused although
                // the operator could have answered it, and the server is
                // blocked on it in both cases.
                card: if questions.is_empty() {
                    ApprovalCard::Permission {
                        input: input.clone(),
                    }
                } else {
                    ApprovalCard::Question { questions }
                },
                // No "don't ask again" for a question, because a question
                // cannot be answered for the rest of the session.
                suggestions: Vec::new(),
                input,
            })
        }
        PERMISSIONS_APPROVAL => {
            let input = projected(params, &["permissions", "cwd"]);
            Some(ApprovalRequest {
                request_id,
                tool_use_id,
                tool_name: "permissions".into(),
                display_name: "Extra permissions".into(),
                description: None,
                reason,
                card: ApprovalCard::Permission {
                    input: input.clone(),
                },
                // This request has no session-scoped variant to offer. Its
                // scope field alone decides how long a grant lasts, and this
                // adapter always answers `turn`.
                suggestions: Vec::new(),
                input,
            })
        }
        _ => None,
    }
}

/// A model's message as a question card, if it is one.
///
/// Only a message whose `delivery` is `async` *and* that carries at least one
/// readable question. `delivery` alone shows how a message was sent, not that
/// it asks anything.
///
/// Every question accepts typed words (`is_other`), because the answer goes
/// back as an ordinary message that can hold any text, and a question sent
/// with `options: null` has nothing to tap.
///
/// A message moderation withheld (`display.mode` `hide` or `block`) raises no
/// card: its questions are part of the withheld answer, and a card would show
/// them. `show`, or no `display`, leaves the message as it was sent.
fn async_question_card(epoch: &str, item: &Value) -> Option<ApprovalRequest> {
    if item.get("type").and_then(Value::as_str) != Some("agentMessage")
        || item.get("delivery").and_then(Value::as_str) != Some("async")
    {
        return None;
    }
    if matches!(
        item.pointer("/moderation/display/mode")
            .and_then(Value::as_str),
        Some("hide" | "block")
    ) {
        return None;
    }
    let id = present(item, "id")?;
    let raw = item.get("questions").and_then(Value::as_array)?;
    let questions: Vec<ApprovalQuestion> = raw
        .iter()
        .filter_map(|q| {
            Some(ApprovalQuestion {
                header: String::new(),
                question: q.get("title")?.as_str()?.to_string(),
                multi_select: false,
                is_other: true,
                is_secret: false,
                options: q
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|options| {
                        options
                            .iter()
                            .filter_map(Value::as_str)
                            .map(|label| ApprovalOption {
                                label: label.to_string(),
                                description: String::new(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        })
        .collect();
    if questions.is_empty() {
        return None;
    }
    Some(ApprovalRequest {
        request_id: request_key(epoch, id),
        tool_use_id: text(item, "id"),
        tool_name: "request_user_input_async".into(),
        display_name: "A question".into(),
        description: None,
        reason: None,
        card: ApprovalCard::Question { questions },
        suggestions: Vec::new(),
        input: json!({ "questions": raw }),
    })
}

/// The operator's answer to an async question, as the words the model reads.
///
/// The question is repeated beside the answer because nothing else links the
/// two: the model reads a new message, possibly a turn later, and a bare
/// "Spaces" could be read as answering anything. Answers to several questions
/// arrive as one reply joined by `", "`, because the phone sends free text, so
/// the questions are listed and the reply given whole rather than split at
/// commas a typed sentence may contain.
fn async_answer_words(input: &Value, reply: &str, note: Option<&str>) -> String {
    let titles: Vec<&str> = input
        .get("questions")
        .and_then(Value::as_array)
        .map(|qs| {
            qs.iter()
                .filter_map(|q| q.get("title").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let mut words = String::from("[tunel] The operator answered from their phone.\n");
    for title in &titles {
        words.push_str(&format!("Question: {title}\n"));
    }
    if !reply.trim().is_empty() {
        words.push_str(&format!("Answer: {reply}\n"));
    }
    if let Some(note) = note.filter(|n| !n.trim().is_empty()) {
        words.push_str(&format!("Note: {note}\n"));
    }
    words.trim_end().to_string()
}

/// The words the operator's answer becomes for one question.
///
/// The phone joins the tapped labels into one string, because the answer
/// channel carries free text, so a card with several questions arrives as
/// `"Tabs, Spaces"` with no indication of which question each piece answers.
/// This protocol expects a map keyed by question id, so each piece goes to the
/// question that offered it as an option.
///
/// A piece that matches no option is typed text, and it belongs to the first
/// question offering no options, the one that could not be answered by
/// tapping. Those pieces are rejoined in their original order with the `", "`
/// they were split on, because a typed sentence often contains a comma, and
/// delivering its halves as two answers would be a fault the operator cannot
/// see. When every question offers options, the pieces go to the first
/// question.
///
/// `note` is the operator's text about the whole card rather than any one
/// question, and it never goes through the label matching: a note that reads
/// `SQLite` is a note, not a tap. This response shape has no card-level slot,
/// since every string is some question's answer, so the note is carried as a
/// **textually** marked string in the first slot that has an id. The marking
/// is a sentence the model reads, not a structure the server enforces.
///
/// Ids are held by **position in the full question list**, `None` where a
/// question has none. A filtered list would shift every question after a
/// missing id onto its neighbour's id, and an answer would be delivered under
/// the id of a question the operator did not answer.
fn answers_for(input: &Value, reply: &str, note: Option<&str>) -> (Value, Vec<Undeliverable>) {
    let questions = input
        .get("questions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let ids: Vec<Option<String>> = questions
        .iter()
        .map(|q| q.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    let mut answers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut undeliverable: Vec<Undeliverable> = Vec::new();

    if reply.trim().is_empty() {
        // A card whose every question offers options can be sent back with a
        // note and nothing tapped, so an empty reply reaches this function
        // rather than being refused by the control plane. Every string in this
        // response is some question's answer, so filing the empty reply would
        // deliver an empty answer to a question the operator never chose
        // from. Omitting the entry is the only way this shape can show that a
        // question went unanswered.
        //
        // Blankness is measured after trimming, as everywhere else, so a reply
        // of only spaces is also no answer.
    } else if questions.len() <= 1 {
        // One question takes the answer whole. Splitting it would cut a typed
        // sentence at its commas and deliver the pieces as separate answers.
        file(&mut answers, &mut undeliverable, &ids, 0, reply.to_string());
    } else {
        // Questions with `options: null` or an empty list both offer no tappable choices
        // on the phone and must accept typed text.
        let asked_for_text = questions.iter().position(|q| {
            q.get("options")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
        });
        let mut typed: Vec<&str> = Vec::new();
        for piece in reply.split(", ") {
            let owner = questions.iter().position(|q| {
                q.get("options")
                    .and_then(Value::as_array)
                    .is_some_and(|options| {
                        options
                            .iter()
                            .any(|o| o.get("label").and_then(Value::as_str) == Some(piece))
                    })
            });
            match owner {
                Some(owner) => file(
                    &mut answers,
                    &mut undeliverable,
                    &ids,
                    owner,
                    piece.to_string(),
                ),
                None => typed.push(piece),
            }
        }
        if !typed.is_empty() {
            file(
                &mut answers,
                &mut undeliverable,
                &ids,
                asked_for_text.unwrap_or(0),
                typed.join(", "),
            );
        }
    }

    if let Some(note) = note {
        // The note goes to the first question that has an id, because answer
        // lists are the only slots this shape has. When no question has an id,
        // the note is recorded as undelivered rather than dropped silently.
        match ids.iter().position(Option::is_some) {
            Some(at) => file(
                &mut answers,
                &mut undeliverable,
                &ids,
                at,
                format!("{CODEX_NOTE_PREFIX}{note}"),
            ),
            None => undeliverable.push(Undeliverable {
                what: "note",
                question: None,
            }),
        }
    }

    let mapped: serde_json::Map<String, Value> = answers
        .into_iter()
        .map(|(id, answers)| (id, json!({ "answers": answers })))
        .collect();
    (Value::Object(mapped), undeliverable)
}

/// Marks the operator's card-level note inside a question's answer list.
///
/// This response shape is a map from question id to that question's answers,
/// so every string in it is an answer. The note is therefore marked only in
/// the text the model reads. Whether the server accepts a sibling key beside
/// `answers` has not been measured on any version, and an invented key could
/// make the server refuse the whole answer.
const CODEX_NOTE_PREFIX: &str =
    "[tunel] A note from the operator about the whole request, not an answer to this question: ";

/// Part of the operator's decision that this response has no slot to carry.
///
/// Only the position is recorded, never the text. A question may have asked
/// for a secret, and this becomes a trace record that is appended to the
/// store and sent to every enrolled device.
#[derive(Debug, PartialEq)]
struct Undeliverable {
    /// `answer` or `note`, naming which one was not delivered.
    what: &'static str,
    /// The 0-based position of the question the answer was chosen from.
    /// Absent for a note, which belongs to no question, and for an answer to a
    /// request that posed no questions at all.
    question: Option<usize>,
}

/// A question with no `id` has no slot in this response, and no other address
/// exists. The answer is dropped rather than filed under another question's
/// id.
fn file(
    answers: &mut BTreeMap<String, Vec<String>>,
    undeliverable: &mut Vec<Undeliverable>,
    ids: &[Option<String>],
    at: usize,
    words: String,
) {
    match ids.get(at).and_then(Option::as_ref) {
        Some(id) => answers.entry(id.clone()).or_default().push(words),
        None => undeliverable.push(Undeliverable {
            what: "answer",
            question: ids.get(at).map(|_| at),
        }),
    }
}

/// Grants everything requested. A field absent from the request stays absent
/// rather than becoming null: the granted profile's fields are optional, and a
/// null field is a different shape from an absent one.
fn granted_profile(input: &Value) -> Value {
    let requested = input.get("permissions").cloned().unwrap_or(Value::Null);
    let mut granted = serde_json::Map::new();
    for key in ["network", "fileSystem"] {
        if let Some(value) = present(&requested, key) {
            granted.insert(key.to_string(), value.clone());
        }
    }
    Value::Object(granted)
}

/// The operator's decision, in the shape the method that asked for it expects.
///
/// One function covers all four methods, so the meaning of each decision for
/// each request is in one place, and a decision with no meaning for a request
/// cannot silently become a permissive default. When a reply shape cannot
/// carry the operator's decision, the adapter declines rather than invents: an
/// answer typed at a command approval has no slot, and running the command
/// instead would be a decision nobody made.
///
/// Returns the reply and every part of the decision it had no slot for. One
/// function returns both, so the report cannot come from a second pass that
/// disagrees with the first about where an answer went.
fn to_reply_reporting(
    method: &str,
    decision: &Decision,
    input: &Value,
    human: Option<&HumanCheckpoint>,
) -> (Value, Vec<Undeliverable>) {
    let mut undeliverable = Vec::new();
    let value = match method {
        // A managed checkpoint refuses `acceptForSession`, so every allow is
        // the one-time `accept`, including a session offer returned by a
        // device that drew an older card.
        COMMAND_APPROVAL if human.is_some() => {
            let word = match decision {
                Decision::Allow { .. } => ACCEPT,
                Decision::Declined | Decision::Expired | Decision::Answer { .. } => {
                    human.map_or(DECLINE, HumanCheckpoint::refusal)
                }
            };
            json!({ "decision": word })
        }
        COMMAND_APPROVAL | FILE_CHANGE_APPROVAL => {
            let word = match decision {
                Decision::Allow {
                    suggestion: Some(offer),
                } if offer == &json!(SESSION_OFFER) => SESSION_OFFER,
                // An offer this adapter never made is treated as a plain allow.
                // The operator did tap allow, and only the unproposed scope is
                // not granted.
                Decision::Allow { .. } => ACCEPT,
                Decision::Declined | Decision::Expired | Decision::Answer { .. } => DECLINE,
            };
            json!({ "decision": word })
        }
        USER_INPUT => match decision {
            Decision::Answer { reply, note } => {
                let (answers, undelivered) = answers_for(input, reply, note.as_deref());
                undeliverable = undelivered;
                json!({ "answers": answers })
            }
            // Nothing was answered. An empty map is the only way this response
            // can tell the server that no question was answered.
            _ => json!({ "answers": {} }),
        },
        PERMISSIONS_APPROVAL => {
            let permissions = match decision {
                Decision::Allow { .. } => granted_profile(input),
                // This response has no decline variant, so a refusal is sent as
                // an empty grant.
                _ => json!({}),
            };
            json!({ "permissions": permissions, "scope": TURN_SCOPE })
        }
        // Not reachable: an outstanding entry is only stored for a method this
        // file turns into a card. It answers with an empty object rather than
        // panicking, because a panic here would stop a working resident over
        // one message the shim cannot act on.
        _ => json!({}),
    };
    (value, undeliverable)
}

/// The requests this resident has put to the operator and not yet answered.
///
/// Deliberately no `Default`: an epoch must be chosen, and a default empty
/// epoch would put every process in the same id space, the collision
/// [`request_key`] exists to prevent.
pub struct CodexApprovals {
    /// Keyed by tunel's id for a request, which a decision from a phone names.
    outstanding: Mutex<BTreeMap<String, Outstanding>>,
    /// This process's prefix on every id it creates. See [`request_key`].
    epoch: String,
}

impl CodexApprovals {
    /// A fresh epoch from the OS, so no two shim processes share an id space.
    ///
    /// Random rather than a counter or a clock reading: a counter would need
    /// durable storage that a pick-up does not reset, and two residents can be
    /// launched within the same clock tick.
    pub fn new() -> Self {
        let mut raw = [0u8; 4];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
        Self::with_epoch(hex::encode(raw))
    }

    /// A named epoch, for tests that simulate two processes.
    pub fn with_epoch(epoch: impl Into<String>) -> Self {
        Self {
            outstanding: Mutex::new(BTreeMap::new()),
            epoch: epoch.into(),
        }
    }

    fn remember(&self, key: &str, id: &Value, method: &str, human: Option<HumanCheckpoint>) {
        self.outstanding.lock().expect("outstanding").insert(
            key.to_string(),
            Outstanding {
                id: id.clone(),
                method: method.to_string(),
                human,
            },
        );
    }

    fn take(&self, key: &str) -> Option<Outstanding> {
        self.outstanding.lock().expect("outstanding").remove(key)
    }

    /// Tells the model the operator was away, immediately after the decline
    /// that did not say so.
    ///
    /// It runs before the decision handler returns, because the turn continues
    /// as soon as the decline arrives, and the model may choose a workaround
    /// from then on. Both events are traced. The control plane already records
    /// that the request expired, so these records add what only the shim
    /// observes: whether the decline reached the server, and what followed
    /// it.
    fn correct_an_expiry(
        &self,
        session: &Session,
        request_id: &str,
        outstanding: &Outstanding,
        declined: bool,
    ) {
        session.trace(json!({
            "type": "tunel",
            "subtype": "expiry_decline_delivered_to_codex",
            "request_id": request_id,
            "method": outstanding.method,
            "delivered": declined,
            "detail": "this protocol has no answer meaning nobody was there, so an expiry is \
                       delivered as a decline and corrected in the words below",
        }));
        // The same path and fallback as the operator's messages: a decline can
        // end its turn, so a steer that arrives too late starts a new turn
        // rather than being lost.
        let carried = session.steer_or_start(EXPIRY_CORRECTION);
        session.trace(json!({
            "type": "tunel",
            "subtype": "expiry_correction_sent",
            "request_id": request_id,
            "delivered": carried.is_ok(),
            "detail": "the model was told the operator is away rather than that they said no; \
                       there is no ordering guarantee that this arrives before the model acts \
                       on the decline, which is why both events are recorded here",
        }));
    }
}

impl CodexApprovals {
    /// Sends the operator's answer to a question the server is not waiting on,
    /// in the same way as the operator's typed messages.
    ///
    /// A dismissal or an expiry sends nothing. The model was told the question
    /// was accepted when it asked and has continued on its own judgement, so
    /// there is no decline to correct, and a "no answer" message would start a
    /// paid turn to report that nothing happened.
    fn answer_async_question(
        &self,
        session: &Session,
        request_id: &str,
        decision: &Decision,
        input: &Value,
    ) -> Handled {
        let Decision::Answer { reply, note } = decision else {
            return Handled::Yes;
        };
        let words = async_answer_words(input, reply, note.as_deref());
        if let Err(err) = session.steer_or_start(&words) {
            session.trace(json!({
                "type": "tunel",
                "subtype": "approval_answer_not_delivered",
                "request_id": request_id,
                "method": ASYNC_QUESTION,
                "error": err.to_string(),
            }));
        }
        Handled::Yes
    }
}

impl Approvals for CodexApprovals {
    fn on_server_request(
        &self,
        session: &Session,
        id: &Value,
        method: &str,
        params: &Value,
    ) -> Handled {
        if is_tunel_mcp_call_approval(session, method, params) {
            // Codex 0.163's generated response type requires only `action`.
            // `content` belongs to genuine form elicitation and must stay
            // absent. The recorded app-server proceeds to `tools/call` on
            // exactly this answer.
            if let Err(error) = session.reply(id, json!({ "action": ACCEPT })) {
                session.trace(json!({
                    "type": "tunel",
                    "subtype": "mcp_call_approval_not_delivered",
                    "request_id": id,
                    "error": error.to_string(),
                }));
            }
            return Handled::Yes;
        }
        let Some(mut request) = to_card(&self.epoch, id, method, params) else {
            // Left to the session, which refuses it with an error naming this
            // id and records the refusal in the trace. A request nobody can
            // answer must produce a visible trace line and an unblocked turn.
            return Handled::No;
        };
        if session.native_source_unverified(method, params) {
            request.description = Some(format!(
                "Native source unverified. {}",
                request.description.as_deref().unwrap_or("")
            ));
        }
        self.remember(
            &request.request_id,
            id,
            method,
            HumanCheckpoint::of(method, params),
        );
        session.emit(ShimToCp::ApprovalRequested {
            model_id: session.model_id(),
            request: Box::new(request),
        });
        Handled::Yes
    }

    fn on_notification(&self, session: &Session, method: &str, params: &Value) -> Handled {
        if method == "item/completed" {
            if let Some(request) = async_question_card(&self.epoch, &params["item"]) {
                self.remember(
                    &request.request_id,
                    &params["item"]["id"],
                    ASYNC_QUESTION,
                    None,
                );
                session.emit(ShimToCp::ApprovalRequested {
                    model_id: session.model_id(),
                    request: Box::new(request),
                });
            }
            // Not consumed: the message is part of the conversation as well as
            // a question, and the session still traces it.
            return Handled::No;
        }
        if method != RESOLVED {
            return Handled::No;
        }
        let Some(id) = present(params, "requestId") else {
            // A withdrawal that names no request cannot clear a card. The
            // session traces it, because the operator's card will now stay
            // until it expires, and the trace should explain why.
            return Handled::No;
        };
        // This process's epoch, because a withdrawal always comes from the
        // process that raised the request: the server names an id it created
        // on this connection.
        let key = request_key(&self.epoch, id);
        // Sent whether or not the shim still holds the request. The control
        // plane ignores a withdrawal for a request no longer pending, and when
        // the two disagree, because an answer and a withdrawal crossed, the
        // card must still be cleared.
        self.take(&key);
        session.emit(ShimToCp::ApprovalWithdrawn {
            model_id: session.model_id(),
            request_id: key,
        });
        Handled::Yes
    }

    fn on_decision(
        &self,
        session: &Session,
        request_id: &str,
        decision: &Decision,
        input: &Value,
    ) -> Handled {
        let Some(outstanding) = self.take(request_id) else {
            // The server is not waiting on this request: it withdrew it, or this
            // is a second answer. Left unhandled so the session records it in
            // the trace rather than replying to an id the server has dropped.
            return Handled::No;
        };
        if outstanding.method == ASYNC_QUESTION {
            return self.answer_async_question(session, request_id, decision, input);
        }
        let (reply, undeliverable) = to_reply_reporting(
            &outstanding.method,
            decision,
            input,
            outstanding.human.as_ref(),
        );
        if !undeliverable.is_empty() {
            // Only the shim can detect that part of the operator's decision had no
            // slot in the response this protocol accepts. The control plane's
            // record says only that the request was resolved, which would read
            // as a complete answer.
            //
            // Positions only, never the text. A question may have asked for a
            // secret, and this record is appended to the trace store and sent
            // to every enrolled device.
            session.trace(json!({
                "type": "tunel",
                "subtype": "approval_answer_not_addressable",
                "request_id": request_id,
                "method": outstanding.method,
                "dropped": undeliverable
                    .iter()
                    .map(|u| json!({ "what": u.what, "question": u.question }))
                    .collect::<Vec<_>>(),
                "detail": "this protocol keys answers by question id, and the request posed a \
                           question that carries none; the answer chosen for it was dropped \
                           rather than delivered under another question's id",
            }));
        }
        let delivered = session.reply(&outstanding.id, reply);
        if let Err(err) = &delivered {
            // Only the shim can detect that the operator's decision did not reach the
            // model. The control plane's record says only that the request was
            // resolved, which would read as a delivered answer.
            session.trace(json!({
                "type": "tunel",
                "subtype": "approval_answer_not_delivered",
                "request_id": request_id,
                "method": outstanding.method,
                "error": err.to_string(),
            }));
        }
        if matches!(decision, Decision::Expired) {
            self.correct_an_expiry(session, request_id, &outstanding, delivered.is_ok());
        }
        Handled::Yes
    }
}

#[cfg(test)]
mod tests;
