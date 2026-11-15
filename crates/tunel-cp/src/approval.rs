//! The approval vocabulary: what the harness asks a human, and what a human
//! answers.
//!
//! Everything here is a pure function over JSON. The harness's control request
//! is *projected* into a typed shape rather than passed through, because the
//! approval card is the one screen whose text talks a person into granting
//! authority — it must not be able to render a field nobody validated.
//!
//! The tunnel decides no policy. `suggestions` are the harness's own offers,
//! carried out and back untouched.

use serde::{Deserialize, Serialize};

/// Prefixes the operator's answer to a question tool.
///
/// The permission channel has two response shapes, allow and deny, and neither
/// carries an answer. Deny's `message` is the only free text that reaches the
/// model, so an answer arrives flagged as an error. Rather than leave the model
/// to misread that, the message says what happened.
pub const ANSWER_PREFIX: &str =
    "[tunel] The operator answered from the remote app approval channel: ";

/// Marks the operator's card-level note where the answer to a question ends.
///
/// A separate sentence rather than more of the answer: the note was written
/// about the card, not about any one question, and a model that reads it as an
/// answer to the first question is the misfiling the separate field exists to
/// prevent. The leading newline is what keeps it a sentence of its own in the
/// one string a deny message is.
pub const NOTE_PREFIX: &str =
    "\n[tunel] The operator also left a note about the whole request, which is not an answer to \
     any single question: ";

/// The whole message where the operator wrote a note and answered nothing.
///
/// A card whose every question offers options used to leave no way to say
/// "none of these" without tapping something the operator did not mean, so a
/// note may now travel with no answer beside it. `ANSWER_PREFIX` cannot carry
/// that: it announces an answer and would then stop, and a model reading a
/// sentence that introduces nothing takes the silence after it for the answer.
/// So the introduction says what actually happened instead.
///
/// It says the questions went unanswered, and deliberately does not say they
/// were refused — the operator wrote about the request rather than declining
/// it, and a model that reads one for the other stops doing what nothing told
/// it not to do. That is the same distinction `EXPIRED_MESSAGE` draws.
pub const NOTE_ONLY_PREFIX: &str =
    "[tunel] The operator did not answer the questions from the remote app approval channel, and      they have not declined. They left this note about the request instead: ";

pub const DECLINED_MESSAGE: &str = "[tunel] The operator declined this from the phone.";

/// Silence is not refusal. A model told only "denied" would reasonably try
/// something else; this tells it to stop and wait for the person who is away.
pub const EXPIRED_MESSAGE: &str = "[tunel] No answer arrived from the phone within 15 minutes, so this request expired and the tool did not run. The operator has not declined — they are away. Do not retry; end your turn here and wait for their next message.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalQuestion {
    #[serde(default)]
    pub header: String,
    pub question: String,
    #[serde(default)]
    pub multi_select: bool,
    /// Whether the operator may answer in their own words instead of, or
    /// beside, the options.
    ///
    /// Both harnesses expect the *client* to provide that — it is not an option
    /// the model sends. Codex says so per question (`isOther`, and its tool
    /// refuses a question with no options at all), and Claude's own
    /// `AskUserQuestion` documents that no "Other" option should be written
    /// because one is provided automatically. So this is the flag that decides
    /// whether the card draws a text field, and it is not cosmetic: without it
    /// a model that asked for a typed answer gets a tapped label instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_other: bool,
    #[serde(default)]
    pub options: Vec<ApprovalOption>,
    /// The harness said this question wants an answer that is not echoed and
    /// is not written into the trace. The app renders the card from this type
    /// and cannot see the tool input, so without this field it has no way to
    /// draw a non-echoing field for a question that asked for a credential.
    ///
    /// Skipped when false, and not merely defaulted: the card's bytes are
    /// pinned below, and a field that always serialized would add
    /// `"is_secret": false` to every question card every harness has ever
    /// sent. `default` is what lets a card stored before this field existed
    /// still be read back.
    ///
    /// It says what was *asked*, and decides nothing about what is kept: the
    /// withholding reads the harness's own request input, not this card.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_secret: bool,
}

/// What kind of card the phone draws. Decided here, once, so the view stays a
/// pure function of a typed value and no renderer sniffs tool names.
///
/// The tag and the three words under it are the wire the app renders from, and
/// this type is their authority: the app carries a view type written against
/// them, and it has a branch per word and nothing for a fourth. Renaming one
/// here is not a refactor of this file — it is a card that arrives on a phone
/// as nothing on the one screen whose text talks a person into granting
/// authority. The words, and the field names under each of them, are pinned to
/// their bytes by a test in this file rather than described in prose beside
/// them, so a rename fails here rather than on the phone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "card", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // Closed wire DTO: the complete write-grant card is one signed/persisted unit.
pub enum ApprovalCard {
    Permission {
        input: serde_json::Value,
    },
    Plan {
        plan: String,
    },
    Question {
        questions: Vec<ApprovalQuestion>,
    },
    WriteGrant {
        operation_id: String,
        owner_id: String,
        owner_generation: String,
        reason: String,
        requested_root: String,
        effective_revision: String,
        desired_revision: String,
        approved_readonly_pins: Vec<String>,
        permanent_exclusions: Vec<String>,
        warnings: Vec<crate::grant::GrantWarning>,
        harness: proto::harness::Harness,
        resumable_session: String,
        owner_scope: String,
        consequence: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// The harness's own id. A decision that does not carry it back is dropped.
    pub request_id: String,
    pub tool_use_id: Option<String>,
    pub tool_name: String,
    #[serde(default)]
    pub display_name: String,
    pub description: Option<String>,
    /// Why the harness is asking, in its own words: `rule`, `subcommandResults`.
    pub reason: Option<String>,
    pub card: ApprovalCard,
    /// The harness's own "don't ask again" offers, untouched.
    #[serde(default)]
    pub suggestions: Vec<serde_json::Value>,
    /// The tool input as it arrived, kept whole so an allow can hand it back
    /// exactly as given.
    pub input: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    Allow {
        suggestion: Option<serde_json::Value>,
    },
    Declined,
    Answer {
        /// The tapped labels and typed words, joined. **May be empty**: a card
        /// whose every question offers options can be sent back with nothing
        /// but a note, which is how the operator says "none of these" without
        /// tapping something they do not mean. Each side reads that for
        /// itself — the deny message says the questions went unanswered rather
        /// than announcing an answer and stopping, the Codex response files no
        /// entry for a question nobody chose from, and the resolution record
        /// writes no reply. What cannot arrive is an answer that is empty *and*
        /// carries no note: the control plane refuses that as a malfunction.
        reply: String,
        /// A note about the whole card, kept apart from `reply` all the way to
        /// the harness. `reply` is one joined string that every adapter takes
        /// apart at `", "` to work out which tapped label answered which
        /// question, so a note carried inside it is cut at its commas and any
        /// fragment equal to an option's label is filed as a choice.
        ///
        /// Skipped when absent, so a shim that predates this field is handed
        /// byte-identical bytes. Such a shim drops the note — a deploy does not
        /// change a resident that is already running.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Expired,
}

/// Projects a harness control request, or `None` if this is not one.
///
/// The control channel carries other subtypes; anything that is not a tool
/// permission must fall through to the trace rather than become a card nobody
/// can answer.
pub fn parse_control_request(v: &serde_json::Value) -> Option<ApprovalRequest> {
    if v.get("type")?.as_str()? != "control_request" {
        return None;
    }
    let req = v.get("request")?;
    if req.get("subtype")?.as_str()? != "can_use_tool" {
        return None;
    }
    let request_id = v.get("request_id")?.as_str()?.to_string();
    let tool_name = req.get("tool_name")?.as_str()?.to_string();
    let input = req.get("input").cloned().unwrap_or(serde_json::Value::Null);
    Some(ApprovalRequest {
        request_id,
        tool_use_id: req
            .get("tool_use_id")
            .and_then(|v| v.as_str())
            .map(String::from),
        display_name: req
            .get("display_name")
            .and_then(|v| v.as_str())
            .unwrap_or(&tool_name)
            .to_string(),
        description: req
            .get("description")
            .and_then(|v| v.as_str())
            .map(String::from),
        reason: req
            .get("decision_reason_type")
            .and_then(|v| v.as_str())
            .map(String::from),
        card: classify(&tool_name, &input),
        suggestions: req
            .get("permission_suggestions")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default(),
        tool_name,
        input,
    })
}

/// A card whose payload is not the shape its tool name promises falls back to
/// a permission card. The operator still sees the raw input and can still
/// answer; the alternative is a request that renders as nothing and blocks the
/// resident for fifteen minutes.
fn classify(tool_name: &str, input: &serde_json::Value) -> ApprovalCard {
    match tool_name {
        "ExitPlanMode" => match input.get("plan").and_then(|p| p.as_str()) {
            Some(plan) => ApprovalCard::Plan {
                plan: plan.to_string(),
            },
            None => ApprovalCard::Permission {
                input: input.clone(),
            },
        },
        "AskUserQuestion" => match input.get("questions").and_then(|q| q.as_array()) {
            Some(raw) => {
                let questions: Vec<ApprovalQuestion> = raw
                    .iter()
                    .filter_map(|q| {
                        Some(ApprovalQuestion {
                            header: q
                                .get("header")
                                .and_then(|h| h.as_str())
                                .unwrap_or("")
                                .to_string(),
                            question: q.get("question")?.as_str()?.to_string(),
                            multi_select: q
                                .get("multiSelect")
                                .and_then(|m| m.as_bool())
                                .unwrap_or(false),
                            // Always, for this tool. Its own description tells
                            // the model not to write an "Other" option because
                            // one is provided automatically — and this is the
                            // client that has to provide it.
                            is_other: true,
                            options: q
                                .get("options")
                                .and_then(|o| o.as_array())
                                .map(|o| {
                                    o.iter()
                                        .filter_map(|opt| {
                                            Some(ApprovalOption {
                                                label: opt.get("label")?.as_str()?.to_string(),
                                                description: opt
                                                    .get("description")
                                                    .and_then(|d| d.as_str())
                                                    .unwrap_or("")
                                                    .to_string(),
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                            // Nothing in this tool's input marks a question
                            // secret, so there is nothing here to read it
                            // from. The compiler asks for a value; false is
                            // what the absence means.
                            is_secret: false,
                        })
                    })
                    .collect();
                if questions.is_empty() {
                    ApprovalCard::Permission {
                        input: input.clone(),
                    }
                } else {
                    ApprovalCard::Question { questions }
                }
            }
            None => ApprovalCard::Permission {
                input: input.clone(),
            },
        },
        _ => ApprovalCard::Permission {
            input: input.clone(),
        },
    }
}

/// The permission channel's two answers, as a closed set.
///
/// The channel has exactly these behaviours and no field for an answer, which
/// is the whole reason three of the four decisions below arrive as a deny that
/// differs only in its words. Written as one enum rather than assembled per
/// decision so that the two shapes cannot drift into each other: a deny cannot
/// grow an `updated_input` — which would tell the harness a tool may run on
/// what the operator typed back — without saying so here, where it is one line
/// from the comment explaining why it must not.
#[derive(Serialize)]
#[serde(tag = "behavior", rename_all = "snake_case")]
enum PermissionResponse<'a> {
    Allow {
        /// The request's own input, handed back unchanged: this tunnel decides
        /// no policy and rewrites no tool call.
        #[serde(rename = "updatedInput")]
        updated_input: &'a serde_json::Value,
        /// The harness's own "don't ask again" offer, if the operator took one,
        /// as the single-element list the channel expects. Borrowed rather than
        /// rebuilt: the harness honours an offer only when it matches what it
        /// itself proposed, so anything that reshaped it here would be a rule
        /// the operator was told was written and was not.
        #[serde(rename = "updatedPermissions", skip_serializing_if = "Option::is_none")]
        updated_permissions: Option<&'a [serde_json::Value; 1]>,
    },
    /// The tool does not run. `message` is the only text that reaches the
    /// model, so it is also the only thing telling a decline, an answer and an
    /// expiry apart — see the three constants above.
    Deny { message: String },
}

/// The envelope the harness reads a decision in. `success` is the transport
/// saying the request was handled, not the operator saying yes: the answer
/// itself is entirely in `response`.
#[derive(Serialize)]
struct ControlResponse<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    response: ResponseEnvelope<'a>,
}

#[derive(Serialize)]
struct ResponseEnvelope<'a> {
    subtype: &'static str,
    /// The harness's own id. A decision that does not carry it back releases
    /// nothing.
    request_id: &'a str,
    response: PermissionResponse<'a>,
}

/// The line written to the harness's stdin. `input` is the request's own input,
/// handed back unchanged on an allow.
pub fn control_response(
    request_id: &str,
    decision: &Decision,
    input: &serde_json::Value,
) -> serde_json::Value {
    // One match from the four decisions to the two behaviours, so which of them
    // lets a tool run is decided in one place a reader can hold at once.
    let response = match decision {
        Decision::Allow { suggestion } => PermissionResponse::Allow {
            updated_input: input,
            updated_permissions: suggestion.as_ref().map(std::array::from_ref),
        },
        Decision::Declined => PermissionResponse::Deny {
            message: DECLINED_MESSAGE.to_string(),
        },
        // The answer, and after it — labelled, on its own line — whatever the
        // operator wrote about the card as a whole. Appending it unlabelled
        // would make it read as more of the answer to the questions above,
        // which is exactly what a field of its own is for.
        //
        // A note may arrive with no answer beside it, so blankness is measured
        // here rather than assumed away: `ANSWER_PREFIX` announces an answer,
        // and following it with nothing tells the model the operator answered
        // and then said nothing, which is not what happened. The last arm's
        // empty reply is refused by the control plane before it can be sent —
        // an answer with neither words nor a note is a malfunction, not a
        // decision — so it is the shape this side cannot be handed rather than
        // one it draws words for.
        Decision::Answer { reply, note } => PermissionResponse::Deny {
            message: match (reply.trim().is_empty(), note) {
                (true, Some(note)) => format!("{NOTE_ONLY_PREFIX}{note}"),
                (_, Some(note)) => format!("{ANSWER_PREFIX}{reply}{NOTE_PREFIX}{note}"),
                (_, None) => format!("{ANSWER_PREFIX}{reply}"),
            },
        },
        Decision::Expired => PermissionResponse::Deny {
            message: EXPIRED_MESSAGE.to_string(),
        },
    };
    // Infallible and stated as such rather than handled: every field is a
    // string, a borrowed `serde_json::Value` that was itself parsed from JSON,
    // or a list of one, and none of those has a shape `to_value` can refuse.
    serde_json::to_value(ControlResponse {
        kind: "control_response",
        response: ResponseEnvelope {
            subtype: "success",
            request_id,
            response,
        },
    })
    .expect("a control response is strings and parsed JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn permission_request() -> serde_json::Value {
        serde_json::json!({
            "type": "control_request",
            "request_id": "req-1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "display_name": "Bash",
                "input": { "command": "echo hi", "description": "Say hi" },
                "description": "Say hi",
                "decision_reason_type": "rule",
                "tool_use_id": "toolu_1"
            }
        })
    }

    #[test]
    fn a_permission_request_is_projected_with_its_input_intact() {
        let req = parse_control_request(&permission_request()).expect("a request");
        assert_eq!(req.request_id, "req-1");
        assert_eq!(req.tool_name, "Bash");
        assert_eq!(req.tool_use_id.as_deref(), Some("toolu_1"));
        assert_eq!(req.reason.as_deref(), Some("rule"));
        assert_eq!(
            req.card,
            ApprovalCard::Permission {
                input: serde_json::json!({ "command": "echo hi", "description": "Say hi" })
            }
        );
    }

    #[test]
    fn a_frame_that_is_not_a_tool_request_is_not_one() {
        // The control channel carries more than permissions; anything else must
        // pass through to the trace untouched rather than becoming a dead card.
        let v = serde_json::json!({
            "type": "control_request",
            "request_id": "req-2",
            "request": { "subtype": "initialize", "tool_name": "Bash" }
        });
        assert!(parse_control_request(&v).is_none());
        assert!(parse_control_request(&serde_json::json!({"type": "assistant"})).is_none());
    }

    #[test]
    fn a_plan_is_classified_by_its_tool_and_carries_the_markdown() {
        let mut v = permission_request();
        v["request"]["tool_name"] = "ExitPlanMode".into();
        v["request"]["input"] = serde_json::json!({ "plan": "# Steps\n\n1. do it" });
        let req = parse_control_request(&v).expect("a request");
        assert_eq!(
            req.card,
            ApprovalCard::Plan {
                plan: "# Steps\n\n1. do it".into()
            }
        );
    }

    #[test]
    fn a_question_carries_every_option_and_its_description() {
        let mut v = permission_request();
        v["request"]["tool_name"] = "AskUserQuestion".into();
        v["request"]["input"] = serde_json::json!({
            "questions": [{
                "question": "Tabs or spaces?",
                "header": "Indentation",
                "multiSelect": false,
                "options": [
                    { "label": "Tabs", "description": "Tab characters" },
                    { "label": "Spaces", "description": "Space characters" }
                ]
            }]
        });
        let req = parse_control_request(&v).expect("a request");
        let ApprovalCard::Question { questions } = &req.card else {
            panic!("expected a question card, got {:?}", req.card);
        };
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].header, "Indentation");
        assert!(!questions[0].multi_select);
        assert_eq!(questions[0].options.len(), 2);
        assert_eq!(questions[0].options[1].label, "Spaces");
        assert_eq!(questions[0].options[1].description, "Space characters");
    }

    #[test]
    fn a_malformed_plan_falls_back_to_a_permission_card() {
        // A card whose payload is not the shape its tool name promises must
        // still be answerable, showing the raw input, rather than vanishing.
        let mut v = permission_request();
        v["request"]["tool_name"] = "ExitPlanMode".into();
        v["request"]["input"] = serde_json::json!({ "plan": 7 });
        let req = parse_control_request(&v).expect("a request");
        assert!(matches!(req.card, ApprovalCard::Permission { .. }));
    }

    #[test]
    fn suggestions_are_carried_verbatim() {
        let mut v = permission_request();
        let sugg = serde_json::json!([
            { "type": "setMode", "mode": "acceptEdits", "destination": "session" }
        ]);
        v["request"]["permission_suggestions"] = sugg.clone();
        let req = parse_control_request(&v).expect("a request");
        assert_eq!(serde_json::Value::from(req.suggestions.clone()), sugg);
    }

    /// The word a card arrives under, as a match with no catch-all: a fourth
    /// card cannot be added without a line here, and the test below spends
    /// that line on the bytes the phone reads. The phone draws the card from
    /// this word alone, and a word it has no branch for renders as nothing on
    /// the one screen whose text talks a person into granting authority.
    fn card_word(card: &ApprovalCard) -> &'static str {
        match card {
            ApprovalCard::Permission { .. } => "permission",
            ApprovalCard::Plan { .. } => "plan",
            ApprovalCard::Question { .. } => "question",
            ApprovalCard::WriteGrant { .. } => "write_grant",
        }
    }

    #[test]
    fn a_claude_question_lets_the_operator_answer_in_their_own_words() {
        // `AskUserQuestion` tells the model not to write an "Other" option
        // because one is provided automatically. This client is what has to
        // provide it, so every question from that tool invites typed words —
        // without this the operator can only tap a label the model wrote.
        let mut v = permission_request();
        v["request"]["tool_name"] = "AskUserQuestion".into();
        v["request"]["input"] = serde_json::json!({
            "questions": [{
                "header": "Indent",
                "question": "Tabs or spaces?",
                "options": [{ "label": "Tabs" }, { "label": "Spaces" }],
            }]
        });
        let req = parse_control_request(&v).expect("a question card");
        let ApprovalCard::Question { questions } = &req.card else {
            panic!("an AskUserQuestion is a question card");
        };
        assert!(
            questions[0].is_other,
            "a Claude question must invite typed words: {questions:?}"
        );
    }

    #[test]
    fn every_card_arrives_under_its_own_word_with_the_fields_it_is_drawn_from() {
        // The card is the trace body the phone renders the approval screen
        // from, so these names are the wire and not an implementation detail:
        // the app's own view type is written against them. The round trip is
        // the second half of the same claim — a held request is written to the
        // pending store as this JSON and read back by the process that
        // answers it, so a name that only serializes is a request that comes
        // back from a restart as an unanswerable one.
        let cards = [
            (
                ApprovalCard::Permission {
                    input: serde_json::json!({ "command": "echo hi" }),
                },
                serde_json::json!({ "card": "permission", "input": { "command": "echo hi" } }),
            ),
            (
                ApprovalCard::Plan {
                    plan: "# Steps\n\n1. do it".into(),
                },
                serde_json::json!({ "card": "plan", "plan": "# Steps\n\n1. do it" }),
            ),
            (
                ApprovalCard::Question {
                    questions: vec![ApprovalQuestion {
                        header: "Indentation".into(),
                        question: "Tabs or spaces?".into(),
                        is_other: false,
                        multi_select: true,
                        options: vec![ApprovalOption {
                            label: "Tabs".into(),
                            description: "Tab characters".into(),
                        }],
                        is_secret: false,
                    }],
                },
                serde_json::json!({
                    "card": "question",
                    "questions": [{
                        "header": "Indentation",
                        "question": "Tabs or spaces?",
                        "multi_select": true,
                        "options": [{ "label": "Tabs", "description": "Tab characters" }]
                    }]
                }),
            ),
            (
                // A question that wants a credential, and the only exemplar
                // here whose bytes carry the flag: it serializes where it is
                // true and nowhere else, so every other question card — which
                // is every card sent before this field existed — is the bytes
                // an already-enrolled device has always read.
                ApprovalCard::Question {
                    questions: vec![ApprovalQuestion {
                        header: "Credential".into(),
                        question: "Paste the deploy token".into(),
                        multi_select: false,
                        // Both flags on one exemplar, so the pin below shows
                        // each appearing only when true.
                        is_other: true,
                        options: vec![],
                        is_secret: true,
                    }],
                },
                serde_json::json!({
                    "card": "question",
                    "questions": [{
                        "header": "Credential",
                        "question": "Paste the deploy token",
                        "multi_select": false,
                        "is_other": true,
                        "options": [],
                        "is_secret": true
                    }]
                }),
            ),
        ];
        for (card, wire) in cards {
            let word = card_word(&card);
            let sent = serde_json::to_value(&card).expect("a card serializes");
            assert_eq!(sent, wire, "the {word} card");
            assert_eq!(sent["card"], word);
            let back: ApprovalCard =
                serde_json::from_value(sent).expect("a card is read back by its own word");
            assert_eq!(back, card, "the {word} card did not survive the round trip");
        }
    }

    #[test]
    fn allowing_returns_the_input_unchanged() {
        let input = serde_json::json!({ "command": "echo hi" });
        let out = control_response("req-1", &Decision::Allow { suggestion: None }, &input);
        assert_eq!(
            out,
            serde_json::json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": "req-1",
                    "response": { "behavior": "allow", "updatedInput": { "command": "echo hi" } }
                }
            })
        );
    }

    #[test]
    fn allowing_with_a_suggestion_returns_it_untouched() {
        let input = serde_json::json!({ "command": "echo hi" });
        let sugg = serde_json::json!({ "type": "setMode", "mode": "acceptEdits", "destination": "session" });
        let out = control_response(
            "req-1",
            &Decision::Allow {
                suggestion: Some(sugg.clone()),
            },
            &input,
        );
        assert_eq!(
            out["response"]["response"]["updatedPermissions"],
            serde_json::json!([sugg])
        );
    }

    #[test]
    fn declining_denies_with_the_declined_message() {
        let out = control_response("r", &Decision::Declined, &serde_json::Value::Null);
        assert_eq!(out["response"]["response"]["behavior"], "deny");
        assert_eq!(
            out["response"]["response"]["message"],
            "[tunel] The operator declined this from the phone."
        );
    }

    #[test]
    fn an_answer_rides_the_deny_message_and_says_why() {
        // The permission channel has no field for an answer; the deny message
        // is the only text that reaches the model, so it has to explain itself.
        let out = control_response(
            "r",
            &Decision::Answer {
                reply: "Spaces".into(),
                note: None,
            },
            &serde_json::Value::Null,
        );
        assert_eq!(out["response"]["response"]["behavior"], "deny");
        assert_eq!(
            out["response"]["response"]["message"],
            "[tunel] The operator answered from the remote app approval channel: Spaces"
        );
    }

    #[test]
    fn an_expiry_says_the_operator_is_away_rather_than_refusing() {
        let out = control_response("r", &Decision::Expired, &serde_json::Value::Null);
        let msg = out["response"]["response"]["message"]
            .as_str()
            .expect("a message");
        assert!(msg.contains("has not declined"), "{msg}");
        assert!(msg.contains("wait for their next message"), "{msg}");
    }

    #[test]
    fn an_allow_hands_the_offer_back_as_one_element_beside_the_input() {
        // Whole-envelope rather than the one field, because an allow is the
        // only response that carries anything but words: the harness honours
        // an offer only when it equals what it itself proposed, so this asserts
        // the nesting the offer arrives in as well as its contents.
        let input = serde_json::json!({ "command": "echo hi", "timeout": 5 });
        let sugg = serde_json::json!({
            "type": "addRules",
            "rules": [{ "toolName": "Bash", "ruleContent": "echo:*" }],
            "behavior": "allow",
            "destination": "session",
            "note": null
        });
        let out = control_response(
            "req-9",
            &Decision::Allow {
                suggestion: Some(sugg.clone()),
            },
            &input,
        );
        assert_eq!(
            out,
            serde_json::json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": "req-9",
                    "response": {
                        "behavior": "allow",
                        "updatedInput": { "command": "echo hi", "timeout": 5 },
                        "updatedPermissions": [sugg]
                    }
                }
            })
        );
    }

    #[test]
    fn a_card_level_note_arrives_as_its_own_sentence_after_the_answer() {
        // This channel has one string to carry everything, so the note cannot
        // be structurally apart from the answer. What it can be is separately
        // labelled — and it has to be, or a note about the whole card reads as
        // more of the answer to the questions on it.
        let out = control_response(
            "r",
            &Decision::Answer {
                reply: "Postgres, Later".into(),
                note: Some("after the freeze, not before".into()),
            },
            &serde_json::Value::Null,
        );
        let message = out["response"]["response"]["message"]
            .as_str()
            .expect("a message")
            .to_string();
        assert!(message.starts_with(ANSWER_PREFIX), "{message}");
        assert!(
            message.contains(NOTE_PREFIX),
            "the note was appended unlabelled: {message}"
        );
        assert!(
            message.ends_with("after the freeze, not before"),
            "{message}"
        );
        // The answer is still whole and still first: the note is added to it,
        // not mixed into it.
        assert!(
            message.starts_with(&format!("{ANSWER_PREFIX}Postgres, Later")),
            "{message}"
        );
    }

    #[test]
    fn a_note_with_no_answer_beside_it_does_not_introduce_an_answer_that_is_not_there() {
        // A card whose every question offers options can now be sent back with
        // nothing but a note — the operator saying "none of these" without
        // tapping something they do not mean. On this channel that reaches the
        // model as one string, and the ordinary prefix announces an answer and
        // then stops: a sentence introducing nothing is worse than no sentence,
        // because the model reads the silence after it as the answer.
        let out = control_response(
            "r",
            &Decision::Answer {
                reply: String::new(),
                note: Some("none of these — use the one already there".into()),
            },
            &serde_json::Value::Null,
        );
        let message = out["response"]["response"]["message"]
            .as_str()
            .expect("a message")
            .to_string();
        assert!(
            !message.contains(ANSWER_PREFIX),
            "an answer was announced and never given: {message}"
        );
        assert_eq!(
            message,
            format!("{NOTE_ONLY_PREFIX}none of these — use the one already there")
        );
    }

    #[test]
    fn a_reply_of_nothing_but_spaces_is_no_answer_either() {
        // Blank by the same measure the control plane uses, which trims before
        // it looks: a reply of whitespace beside a note is the note-only case
        // wearing different bytes, and announcing an answer for it would be the
        // same empty introduction.
        let out = control_response(
            "r",
            &Decision::Answer {
                reply: "   ".into(),
                note: Some("ask me again tomorrow".into()),
            },
            &serde_json::Value::Null,
        );
        assert_eq!(
            out["response"]["response"]["message"],
            format!("{NOTE_ONLY_PREFIX}ask me again tomorrow")
        );
    }

    #[test]
    fn an_answer_with_no_note_is_the_message_it_has_always_been() {
        // The marking is a sentence the model reads, so it must not appear on
        // an answer nobody wrote a note on.
        let out = control_response(
            "r",
            &Decision::Answer {
                reply: "Spaces".into(),
                note: None,
            },
            &serde_json::Value::Null,
        );
        assert_eq!(
            out["response"]["response"]["message"],
            format!("{ANSWER_PREFIX}Spaces")
        );
    }

    #[test]
    fn a_denial_carries_words_and_nothing_the_tool_could_run_from() {
        // A deny is the shape all three refusals take, and an answer is one of
        // them: the channel has no field for an answer at all. Whole-envelope,
        // so a deny that grew an `updatedInput` — which would say a tool may
        // run on the reply the operator typed — fails here.
        let out = control_response(
            "req-9",
            &Decision::Answer {
                reply: "Spaces".into(),
                note: None,
            },
            &serde_json::json!({ "command": "echo hi" }),
        );
        assert_eq!(
            out,
            serde_json::json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": "req-9",
                    "response": {
                        "behavior": "deny",
                        "message": format!("{ANSWER_PREFIX}Spaces"),
                    }
                }
            })
        );
    }

    #[test]
    fn the_three_refusals_are_one_behaviour_and_three_different_messages() {
        // The model is told apart from the channel: all three are denies, so
        // the only thing distinguishing "the operator said no", "the operator
        // answered" and "the operator is away" is the text. A model that reads
        // an expiry as a decline retries what it was told not to do, and one
        // that reads an answer as a decline never sees the answer at all.
        let null = serde_json::Value::Null;
        let messages: Vec<String> = [
            Decision::Declined,
            Decision::Answer {
                reply: "Spaces".into(),
                note: None,
            },
            Decision::Expired,
        ]
        .iter()
        .map(|d| {
            let out = control_response("r", d, &null);
            assert_eq!(out["response"]["response"]["behavior"], "deny", "{d:?}");
            out["response"]["response"]["message"]
                .as_str()
                .expect("a message")
                .to_string()
        })
        .collect();
        let [declined, answered, expired] = <[String; 3]>::try_from(messages).expect("three");
        assert_ne!(declined, expired);
        assert_ne!(declined, answered);
        assert_ne!(answered, expired);
        // And each says which of the three it is, in words, since the words are
        // all the model gets.
        assert!(declined.contains("declined"), "{declined}");
        assert!(answered.starts_with(ANSWER_PREFIX), "{answered}");
        assert!(expired.contains("expired"), "{expired}");
    }
}
