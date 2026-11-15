//! The Codex requests a person answers: a server request the harness is
//! blocked on, turned into a card and back again.
//!
//! Four methods reach a phone, and every other server request is refused with
//! an error naming its own id. That refusal is the whole reason this module
//! decides which methods it takes rather than passing everything through: a
//! Codex release that adds a request kind would otherwise block a turn on a
//! question nobody can see, with no pending entry anywhere for the
//! fifteen-minute expiry to release.
//!
//! **Assumption, unmeasured: that a JSON-RPC error reply lets the turn
//! continue rather than aborting it.** Measuring it costs a real turn against
//! the operator's account and that spend is held, so it is written down here
//! as the assumption every refusal rests on rather than as a property of the
//! server. If it turns out an error aborts the turn, the refusal strategy is
//! wrong and what replaces it is a decision, not a repair.
//!
//! Two shapes decided by the operator rather than by this file:
//!
//! - **"Don't ask again" is session-scoped and never beyond it.** The offer
//!   carried to the phone is the bare wire word `acceptForSession`, and the
//!   amendments this protocol also proposes — an execpolicy rule, a network
//!   policy rule — are never offered. A tap on a small screen may grant an
//!   allowance for as long as this resident lives; it may not write a durable
//!   rule into the operator's own configuration, which is held read-only at
//!   the unit for the same reason.
//! - **An expiry declines and then corrects itself.** This protocol has no
//!   "nobody was there" answer: a decline is hard-coded by the server as
//!   `rejected by user` and the turn continues at once. So the decline goes
//!   out, and the words saying the operator was away follow it immediately —
//!   before the decision handler returns, because the window in which the
//!   model may pick a workaround starts the moment the decline lands. Both
//!   events reach the trace, so when the model does act inside that window the
//!   operator can see that it did.
//!
//! `mcpServer/elicitation/request` has two meanings that must not be confused.
//! An MCP server may genuinely ask the operator for form input, which this
//! client does not advertise and refuses by default. Codex 0.163 also uses the
//! same method for its *own* per-call approval before invoking any MCP tool.
//! Tunel admits that second shape only for the MCP server it injected itself:
//! the private bridge is the authority boundary and independently exposes and
//! authorizes each resident tool. Asking the phone to approve that wrapper
//! would duplicate Tunel's own cards, while refusing it makes every coordinator
//! tool fail before it reaches the bridge. The distinction and the accepted
//! response were measured against the production app-server path on 4 November 2026.
//!
//! `attestation/generate` remains gated on a capability the handshake declares
//! false. `item/tool/call` is likewise gated on client-provided tools, of which
//! this client offers none. If either arrives anyway it is refused with
//! everything else, which is the point of refusing by default.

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
/// Codex's app-server asking its client whether a configured MCP call may run.
const MCP_ELICITATION: &str = "mcpServer/elicitation/request";
/// The server saying it no longer needs an answer to a request it made.
const RESOLVED: &str = "serverRequest/resolved";
/// A question the model *sent* rather than asked: the message it wrote through
/// `request_user_input_async`, recognised on `item/completed`.
///
/// Not a method on the wire. This is the name an outstanding entry is filed
/// under, and the word a trace record about one carries, because the server
/// made no request: the tool was answered `accepted` the moment it was called
/// and the turn went on. From `codex-cli 0.153` the model's own instructions
/// point it at this tool rather than `item/tool/requestUserInput`, and until
/// this existed every question it asked reached the phone as a bulleted
/// message and never as a card — measured on `0.157.0` (4 October 2026).
const ASYNC_QUESTION: &str = "agentMessage/asyncQuestions";

/// The one "don't ask again" offer this adapter carries to a phone.
///
/// A bare string and not an object, because that is what the wire word is:
/// `CommandExecutionApprovalDecision` is a union of string variants and object
/// variants, and this is one of the strings. The control plane matches an
/// offer the device returns against the stored request by whole-value
/// equality, so anything reshaped here is an offer that never matches — an
/// allow that silently forgets it was meant to hold for the session, whose
/// only symptom is the same question being asked again.
const SESSION_OFFER: &str = "acceptForSession";

/// The decision word that lets one command or one write proceed.
const ACCEPT: &str = "accept";
/// The decision word that stops it. This protocol has no other refusal: an
/// expiry and a decline arrive at the server as the same word, which is why
/// the correction below exists.
const DECLINE: &str = "decline";

/// Whether this is Codex's measured approval wrapper around a call to the
/// private Tunel MCP bridge, rather than an MCP server's own elicitation.
///
/// The bridge is injected under the exact name `tunel` by `app_server_args`.
/// It still validates the tool name, argument schema and resident authority;
/// this answer merely lets Codex reach it. The empty requested schema matters:
/// a genuine elicitation asks the client to provide content, and must continue
/// to fall through to the default refusal rather than being answered as if the
/// operator had supplied it.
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

/// What a granted permission profile is granted for.
///
/// `turn` and never `session`: a tap on a phone may let a resident past its
/// sandbox for the work in front of it, and a permission profile that outlived
/// the turn would be a durable widening granted by a tap on a small screen.
const TURN_SCOPE: &str = "turn";

/// The words that follow an expiry's decline.
///
/// The server hard-codes `rejected by user` on a decline, which is exactly
/// what an expiry is not: nobody rejected anything, the operator was away.
/// A model that reads one for the other retries what it was told not to do,
/// or works around a refusal that was never given — so this says what
/// happened, and deliberately does not repeat the refusal in other words.
const EXPIRY_CORRECTION: &str = "[tunel] The decline you just received was automatic: no answer arrived from the phone within 15 minutes, so the request expired. The operator is away and made no decision about it. Do not treat that decline as a judgement of the request, and do not retry it or work around it.";

/// One request this side put to the operator, and how to answer it.
///
/// The id is kept exactly as it arrived. `RequestId` is `string | number` on
/// this protocol, and a numeric id answered as a string is an answer the
/// server cannot match to anything it is waiting on.
#[derive(Debug, Clone)]
struct Outstanding {
    id: Value,
    method: String,
}

/// tunel's own id for a request, from the protocol's, stamped with the epoch
/// of the process that raised it.
///
/// tunel identifies a request by a string everywhere — the pending store, the
/// signed frame a phone sends back, the trace record — and this protocol
/// identifies it by a string *or* a number. Rendering the number is what lets
/// the two meet; the original is kept beside it in [`Outstanding`], because
/// the rendering is one-way and the answer has to go back in the type it came
/// in.
///
/// **The epoch is what keeps two processes apart, and it is load-bearing.**
/// Codex numbers its server requests with a counter that starts at 0 in every
/// process, so a pick-up re-issues 0, 1, 2 while the session's trace — which
/// outlives any one process — still holds the *resolutions* of the previous
/// process's 0, 1, 2. Keyed by the bare number, a fresh card matches an old
/// outcome: the phone draws it as already answered and offers no control to
/// answer it with, while the resident is genuinely still waiting. The request
/// then expires, which writes another resolution under the same id, so the
/// next pick-up starts already poisoned. Every id this build mints is unique
/// to the process that minted it, which makes that collision unrepresentable
/// rather than merely unlikely.
fn request_key(epoch: &str, id: &Value) -> String {
    let rendered = match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    format!("{epoch}.{rendered}")
}

/// The value under `key`, or nothing where the server sent `null` — which this
/// protocol does for most optional fields rather than omitting them.
fn present<'a>(params: &'a Value, key: &str) -> Option<&'a Value> {
    params.get(key).filter(|v| !v.is_null())
}

fn text(params: &Value, key: &str) -> Option<String> {
    present(params, key)
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Only the fields named, and only where the server sent one.
///
/// A projection rather than the params as they arrived: this is the one screen
/// whose text talks a person into granting authority, and the fields on it
/// should be the ones somebody chose to put there. `threadId` and `turnId`
/// are the ones this deliberately drops — they identify the conversation the
/// operator is already looking at and say nothing about the decision.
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
/// them, and they ride `ApprovalRequest.input` instead — see [`to_card`].
/// Secrecy is on the card because the screen is drawn from it: a question
/// whose answer must not echo needs a field that does not echo, and the app
/// cannot see the tool input. The flag serializes only where it is true, so a
/// device that has not taken this build reads the same bytes it read before
/// for every question that is not secret.
///
/// Putting it on the card does not move where the withholding is decided:
/// that reads the request's own input, and this is a projection for drawing.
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
                        // This protocol asks one thing at a time: a question
                        // carries no multi-select flag, and its answer is a
                        // list only so a client that offers "other" can send
                        // free text beside a label.
                        multi_select: false,
                        // The server's own flag for "the operator may type
                        // something else". Measured, not assumed: a real
                        // request carried it true on every question, beside
                        // three non-empty options (27 August 2026).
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

/// A server request as a card for the operator, or nothing if it is not one of
/// the four this build can put to a person.
///
/// `input` is what comes back with the operator's decision, so it carries
/// whatever answering needs: for a question that is the questions themselves,
/// ids and `isSecret` included, because the control plane reads secrecy from
/// there when it decides whether an answer may be written into the trace.
/// This side cannot withhold that answer — it never writes that record — so
/// passing the flag through is the whole of what it can do about it.
pub fn to_card(epoch: &str, id: &Value, method: &str, params: &Value) -> Option<ApprovalRequest> {
    let request_id = request_key(epoch, id);
    let reason = text(params, "reason");
    let tool_use_id = text(params, "itemId");
    match method {
        COMMAND_APPROVAL => {
            let input = projected(params, &["command", "cwd", "commandActions"]);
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
                suggestions: vec![json!(SESSION_OFFER)],
                input,
            })
        }
        FILE_CHANGE_APPROVAL => {
            // The installed build's params for this carry no diff: the change
            // itself arrives as a `fileChange` item on the trace, beside this
            // card, and what is asked here is write access. `grantRoot` is the
            // directory that access would cover, which is the part of the
            // decision the operator cannot get anywhere else.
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
                // A request with no readable question still becomes a card,
                // showing what arrived: the alternative is a refusal for a
                // request the operator could have answered, and the server is
                // blocked on it either way.
                card: if questions.is_empty() {
                    ApprovalCard::Permission {
                        input: input.clone(),
                    }
                } else {
                    ApprovalCard::Question { questions }
                },
                // No "don't ask again" for a question: there is no such thing
                // as answering one for the rest of the session.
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
                // This request has no session-scoped variant to offer: its own
                // scope field is the only thing that decides how long a grant
                // lasts, and this adapter always answers `turn`.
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
/// readable question: `delivery` alone marks how a message was sent, not that
/// it asks anything.
///
/// Every question accepts typed words (`is_other`), because the answer goes
/// back as an ordinary message and so has room for anything — and a question
/// sent with `options: null` has nothing to tap at all.
fn async_question_card(epoch: &str, item: &Value) -> Option<ApprovalRequest> {
    if item.get("type").and_then(Value::as_str) != Some("agentMessage")
        || item.get("delivery").and_then(Value::as_str) != Some("async")
    {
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
/// The question is repeated beside the answer because nothing else ties the
/// two together: the model is reading a new message, possibly a turn later,
/// and a bare "Spaces" would answer whatever it happened to be thinking about.
/// Several questions arrive as one reply joined by `", "` — the phone sends
/// free text — so they are listed and the reply given whole, rather than split
/// at commas a typed sentence may well contain.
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
/// The phone joins what was tapped into one string, because the answer channel
/// carries free text — so a card with several questions arrives here as
/// `"Tabs, Spaces"` with nothing saying which question each piece answered.
/// This protocol wants a map keyed by question id, so each piece goes to the
/// question that offered it as an option.
///
/// What matches no option is what typed text looks like, and it belongs to the
/// question that could not be answered by tapping: the first one offering no
/// options. Those pieces are rejoined in the order they were written, with the
/// `", "` they were split on, because a typed sentence with a comma in it is
/// ordinary and delivering its halves as two answers is a malfunction the
/// operator has no way to see. Where every question offered options there is
/// no such question, and the pieces go to the first one — which is where they
/// went before any question could ask for text.
///
/// `note` is the operator's words about the card as a whole rather than about
/// any one question, and it never passes through the label matching above: a
/// note that happens to read `SQLite` is a note, not a tap. This response shape
/// has no card-level slot — every place a string can go is some question's
/// answer list — so the note is carried as a **textually** marked string in the
/// first answered-by-id slot. That marking is a sentence the model reads, not a
/// structure the server enforces, and this comment says so rather than
/// promising a distinction the protocol does not have.
///
/// Ids are held by **position in the full question list**, `None` where a
/// question carries none. A filtered list would shift every question after a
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
        // note and nothing tapped, so an empty reply is a shape that arrives
        // here rather than one the control plane refuses. It is not an answer
        // to anything, and every string in this response is some question's
        // answer — so filing it would deliver an empty answer to a question
        // the operator never chose from. Carrying no entry is the only way
        // this shape has of saying a question went unanswered.
        //
        // Blank by the same measure every other side uses, which trims before
        // it looks: a reply of nothing but spaces is the same non-answer
        // wearing different bytes.
    } else if questions.len() <= 1 {
        // One question takes the answer whole. Splitting it would cut a typed
        // sentence at its commas and deliver the pieces as separate answers.
        file(&mut answers, &mut undeliverable, &ids, 0, reply.to_string());
    } else {
        // A question with `options: null` and one with an empty list are the
        // same thing to the operator: a card with nothing on it to tap.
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
        // The first question that has an id, because that is the only kind of
        // slot this shape has. Where no question has one there is nowhere to
        // put it and it is recorded as undelivered rather than dropped in
        // silence.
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
/// and nothing in it is anywhere other than an answer. So the distinction is
/// made in the words the model reads and nowhere else: whether the server
/// tolerates a sibling key beside `answers` is unmeasured on every version, and
/// inventing one would risk the whole answer being refused.
const CODEX_NOTE_PREFIX: &str =
    "[tunel] A note from the operator about the whole request, not an answer to this question: ";

/// Something the operator sent that this response has no slot to carry.
///
/// Only the position is recorded, never the words. A question may have asked
/// for a secret, and what this becomes is a trace record — appended to the
/// store and broadcast to every enrolled device.
#[derive(Debug, PartialEq)]
struct Undeliverable {
    /// `answer` or `note`, so the record says which of the two went nowhere.
    what: &'static str,
    /// The 0-based position of the question the answer was chosen from.
    /// Absent for a note, which belongs to no question, and for an answer to a
    /// request that posed no questions at all.
    question: Option<usize>,
}

/// Files one string under the question at `at`, or records that it could not
/// be filed.
///
/// A question with no `id` has no slot in this response and there is no other
/// address to invent — so the answer is dropped rather than delivered under
/// some other question's id, which is what filing it anywhere else would be.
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

/// Everything asked for, as a grant. Absent halves stay absent rather than
/// becoming null: the granted profile's fields are optional, and a null one is
/// not the same shape as one that was never there.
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
/// One function over all four, so what each decision means to each request
/// stays readable in one place — and so a decision that has no meaning for a
/// request cannot quietly become a permissive default. Where a shape has no
/// way to carry what the operator did, this side refuses rather than invents:
/// an answer typed at a command approval has nowhere to go, and letting the
/// command run instead would be this adapter deciding something nobody did.
///
/// Returns the reply and everything the operator sent that it had no slot for.
/// Two returns rather than two functions, so the report cannot be computed by a
/// second pass that disagrees with the first about where an answer went.
fn to_reply_reporting(
    method: &str,
    decision: &Decision,
    input: &Value,
) -> (Value, Vec<Undeliverable>) {
    let mut undeliverable = Vec::new();
    let value = match method {
        COMMAND_APPROVAL | FILE_CHANGE_APPROVAL => {
            let word = match decision {
                Decision::Allow {
                    suggestion: Some(offer),
                } if offer == &json!(SESSION_OFFER) => SESSION_OFFER,
                // An offer this side never made, honoured as a plain allow:
                // the operator did tap allow, and the only thing that is not
                // granted is a scope nobody here proposed.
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
            // Nothing was answered, and this response has no other way to say
            // so: an empty map is the server hearing that no question came
            // back with words.
            _ => json!({ "answers": {} }),
        },
        PERMISSIONS_APPROVAL => {
            let permissions = match decision {
                Decision::Allow { .. } => granted_profile(input),
                // This response has no decline variant, so a refusal is a
                // grant of nothing.
                _ => json!({}),
            };
            json!({ "permissions": permissions, "scope": TURN_SCOPE })
        }
        // Not reachable: nothing outstanding is ever recorded under a method
        // this file did not card. Answering with an empty object rather than
        // panicking, because a shim that died here would take a working
        // resident down over a message it could simply not act on.
        _ => json!({}),
    };
    (value, undeliverable)
}

/// The requests this resident has put to the operator and is still holding.
///
/// No `Default`, deliberately: an epoch has to be chosen, and one defaulted to
/// the empty string would put every process back in the same id space — the
/// exact collision [`request_key`] exists to prevent, reintroduced silently by
/// a derive.
pub struct CodexApprovals {
    /// Keyed by tunel's id for a request, which is what a decision from a
    /// phone comes back naming.
    outstanding: Mutex<BTreeMap<String, Outstanding>>,
    /// This process's stamp on every id it mints. See [`request_key`].
    epoch: String,
}

impl CodexApprovals {
    /// A fresh epoch from the OS, so no two shim processes share an id space.
    ///
    /// Random rather than a counter or a clock reading: there is nowhere
    /// durable to keep a counter that a pick-up would not reset — resetting
    /// is the whole defect — and two residents can be launched inside the
    /// same clock tick.
    pub fn new() -> Self {
        let mut raw = [0u8; 4];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
        Self::with_epoch(hex::encode(raw))
    }

    /// A named epoch, for tests that need to pose two processes.
    pub fn with_epoch(epoch: impl Into<String>) -> Self {
        Self {
            outstanding: Mutex::new(BTreeMap::new()),
            epoch: epoch.into(),
        }
    }

    fn remember(&self, key: &str, id: &Value, method: &str) {
        self.outstanding.lock().expect("outstanding").insert(
            key.to_string(),
            Outstanding {
                id: id.clone(),
                method: method.to_string(),
            },
        );
    }

    fn take(&self, key: &str) -> Option<Outstanding> {
        self.outstanding.lock().expect("outstanding").remove(key)
    }

    /// Says the operator was away, immediately after the decline that did not.
    ///
    /// Before the decision handler returns, because the turn continues the
    /// moment the decline lands and the window in which the model may choose a
    /// workaround starts there. Both events are traced: the control plane
    /// already records that the request expired, so what goes here is what
    /// only this side knows — that the decline reached the server, and what
    /// followed it.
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
        // The same path the operator's own words take, and the same fallback:
        // a decline can end the turn it belonged to, so a steer that arrives
        // too late becomes a turn of its own rather than vanishing.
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
    /// The operator's answer to a question nothing on the server is waiting
    /// on, said to the model the way their typed words are.
    ///
    /// A dismissal or an expiry sends nothing. The model was told the question
    /// was accepted the moment it asked and has carried on with its own
    /// judgement, so there is no decline to correct — and a message saying
    /// "no answer" would start a paid turn to report that nothing happened.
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
            // absent here; the recorded app-server proceeds to tools/call on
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
            // id and says so in the trace. Not handled here rather than
            // handled silently: a request nobody can answer must produce a
            // visible line and an unblocked turn.
            return Handled::No;
        };
        if session.native_source_unverified(method, params) {
            request.description = Some(format!(
                "Native source unverified. {}",
                request.description.as_deref().unwrap_or("")
            ));
        }
        self.remember(&request.request_id, id, method);
        session.emit(ShimToCp::ApprovalRequested {
            model_id: session.model_id(),
            request: Box::new(request),
        });
        Handled::Yes
    }

    fn on_notification(&self, session: &Session, method: &str, params: &Value) -> Handled {
        if method == "item/completed" {
            if let Some(request) = async_question_card(&self.epoch, &params["item"]) {
                self.remember(&request.request_id, &params["item"]["id"], ASYNC_QUESTION);
                session.emit(ShimToCp::ApprovalRequested {
                    model_id: session.model_id(),
                    request: Box::new(request),
                });
            }
            // Never taken: the message is part of the conversation as well as
            // a question, and the session still traces it.
            return Handled::No;
        }
        if method != RESOLVED {
            return Handled::No;
        }
        let Some(id) = present(params, "requestId") else {
            // A withdrawal that names nothing cannot clear a card. Left to the
            // session's own rule, which traces it: the operator's card is
            // about to sit there until it expires, and the reason should be
            // readable.
            return Handled::No;
        };
        // This process's epoch, because a withdrawal can only ever come from
        // the process that raised the request it withdraws — the server is
        // naming an id it minted on this connection.
        let key = request_key(&self.epoch, id);
        // Sent whether or not this side is still holding the request. The
        // control plane ignores a withdrawal for something that is no longer
        // pending, and the case where they disagree — an answer and a
        // withdrawal crossing — is exactly the case where the card must end up
        // cleared.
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
            // The server is not waiting on this: it withdrew the request, or
            // this answer is a second one. Left unhandled so the session says
            // so in the trace rather than writing a reply to an id that has
            // moved on.
            return Handled::No;
        };
        if outstanding.method == ASYNC_QUESTION {
            return self.answer_async_question(session, request_id, decision, input);
        }
        let (reply, undeliverable) = to_reply_reporting(&outstanding.method, decision, input);
        if !undeliverable.is_empty() {
            // The other thing only this side knows: part of what the operator
            // sent had no address in the response this protocol accepts. The
            // control plane's own record says the request was resolved, and on
            // its own that would read as an answer that landed whole.
            //
            // Positions only, never the words. A question may have asked for a
            // secret, and this record is appended to the trace store and
            // broadcast to every enrolled device.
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
            // The one thing only this side knows: the operator's tap did not
            // reach the model. The control plane's own record says the request
            // was resolved, and on its own that would read as an answer that
            // landed.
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
