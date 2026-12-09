//! The approval vocabulary: the requests a harness sends for a person to
//! approve, and the decisions sent back.
//!
//! Every function here is a pure function over JSON. The harness's control
//! request is *projected* into a typed shape rather than passed through,
//! because the approval card is the screen on which a person grants authority,
//! and it must render only validated fields.
//!
//! The tunnel applies no policy. `suggestions` are the harness's own offers,
//! sent to the phone and returned unchanged.

use serde::{Deserialize, Serialize};

/// Prefixes the operator's answer to a question tool.
///
/// The permission channel has two response shapes, allow and deny, and neither
/// carries an answer. Deny's `message` is the only free text that reaches the
/// model, so an answer arrives flagged as an error. The prefix states that the
/// message is the operator's answer, so the model does not read it as a
/// refusal.
pub const ANSWER_PREFIX: &str =
    "[tunel] The operator answered from the remote app approval channel: ";

/// Marks where the answer ends and the operator's note about the whole card
/// begins.
///
/// The note is a separate sentence because it is about the card, not about
/// any one question. A model that read it as the answer to the first question
/// would file it wrongly, which the separate `note` field exists to prevent.
/// The leading newline puts it on its own line in the single deny-message
/// string.
pub const NOTE_PREFIX: &str =
    "\n[tunel] The operator also left a note about the whole request, which is not an answer to \
     any single question: ";

/// The whole message when the operator wrote a note and answered no question.
///
/// A card whose every question offers options has no choice meaning "none of
/// these", so the operator may send a note with no answer instead of tapping
/// an option they do not mean. `ANSWER_PREFIX` cannot introduce that case: it
/// announces an answer, and a model that reads an announcement followed by
/// nothing takes the empty text as the answer. This prefix states what
/// happened instead.
///
/// It says the questions went unanswered and does not say they were refused.
/// The operator commented on the request rather than declining it, and a model
/// that reads a comment as a refusal stops work it was not told to stop.
/// `EXPIRED_MESSAGE` draws the same distinction.
pub const NOTE_ONLY_PREFIX: &str =
    "[tunel] The operator did not answer the questions from the remote app approval channel, and      they have not declined. They left this note about the request instead: ";

pub const DECLINED_MESSAGE: &str = "[tunel] The operator declined this from the phone.";

/// An expiry is not a refusal. A model told only "denied" would try another
/// approach, so this message tells it to stop and wait for the operator, who
/// is away.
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
    /// Both harnesses expect the *client* to provide a free-text answer. The
    /// model does not send it as an option. Codex marks it per question
    /// (`isOther`, and its tool refuses a question with no options at all),
    /// and Claude's `AskUserQuestion` documents that no "Other" option should
    /// be written because one is provided automatically. This flag decides
    /// whether the card draws a text field. Without it, a model that asked for
    /// a typed answer receives a tapped label instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_other: bool,
    #[serde(default)]
    pub options: Vec<ApprovalOption>,
    /// The harness marked this question as wanting an answer that is not
    /// echoed and not written into the trace. The app renders the card from
    /// this type and cannot read the tool input, so this field is the only way
    /// it can draw a non-echoing field for a credential question.
    ///
    /// Skipped when false, not only defaulted: a test in this file pins the
    /// card's bytes, and a field that always serialized would add
    /// `"is_secret": false` to every question card. `default` lets a card
    /// stored before this field existed be read back.
    ///
    /// The flag records what was *asked* and does not decide what is
    /// withheld. Withholding reads the harness's own request input, not this
    /// card.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_secret: bool,
}

/// The kind of card the phone draws. It is decided here once, so the view is a
/// pure function of a typed value and no renderer inspects tool names.
///
/// The tag and the variant words under it are the wire format the app renders
/// from, and this type defines them. The app's view type has a branch per word
/// and none for an unknown word, so renaming a variant here makes the card
/// render as nothing on the screen where a person grants authority. A test in
/// this file pins each word and the field names under it to their bytes, so a
/// rename fails here rather than on the phone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "card", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // Wire type: the write-grant card is signed and persisted as one value.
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
    /// The harness's own id. The harness ignores a decision that does not carry
    /// it back.
    pub request_id: String,
    pub tool_use_id: Option<String>,
    pub tool_name: String,
    #[serde(default)]
    pub display_name: String,
    pub description: Option<String>,
    /// Why the harness is asking, in its own words: `rule`, `subcommandResults`.
    pub reason: Option<String>,
    pub card: ApprovalCard,
    /// The harness's own "don't ask again" offers, unchanged.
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
        /// The tapped labels and typed words, joined. **May be empty**: a card whose
        /// every question offers options can be returned with only a note rejecting all
        /// options, without selecting an unintended option. Each consumer preserves the
        /// absence of an answer: the deny message says the questions went unanswered, the
        /// Codex response omits entries for questions with no choice, and the resolution
        /// record writes no reply. The control plane refuses an empty answer with no note
        /// as a malfunction.
        reply: String,
        /// A note about the whole card, kept separate from `reply` up to the
        /// harness. Every adapter splits `reply` at `", "` to match tapped
        /// labels to questions, so a note inside it would be split at its
        /// commas and any fragment equal to an option's label filed as a
        /// choice.
        ///
        /// Skipped when absent, so a shim built before this field receives
        /// identical bytes. Such a shim drops the note, and a deploy does not
        /// replace the shim of a resident that is already running.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Expired,
}

/// Projects a harness control request, or `None` if this is not one.
///
/// The control channel carries other subtypes. Anything that is not a tool
/// permission is passed to the trace rather than turned into a card nobody can
/// answer.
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
        // Claude saves no rule from this answer, so an offer to save one
        // would promise something that never happens.
        suggestions: if req
            .get("suppress_always_allow_rule")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            Vec::new()
        } else {
            req.get("permission_suggestions")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default()
        },
        tool_name,
        input,
    })
}

/// A card whose payload does not match the shape its tool name implies falls
/// back to a permission card. The operator still sees the raw input and can
/// answer. Otherwise the request would render as nothing and block the
/// resident until it expires after `APPROVAL_EXPIRY`.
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
                            // Always true for this tool. Its description tells
                            // the model not to write an "Other" option because
                            // one is provided automatically, and this client
                            // provides it.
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
                            // This tool's input has no field that marks a
                            // question secret.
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

/// The permission channel's two responses, as a closed set.
///
/// The channel has exactly these two behaviours and no answer field, so three
/// of the four [`Decision`] variants are sent as a deny that differs only in
/// its message. One enum, rather than a shape built per decision, keeps the two
/// apart: a deny cannot gain an `updated_input`, which would let the harness
/// run a tool on what the operator typed, without a change to this type.
#[derive(Serialize)]
#[serde(tag = "behavior", rename_all = "snake_case")]
enum PermissionResponse<'a> {
    Allow {
        /// The request's own input, returned unchanged. The tunnel applies no
        /// policy and rewrites no tool call.
        #[serde(rename = "updatedInput")]
        updated_input: &'a serde_json::Value,
        /// The harness's own "don't ask again" offer, if the operator chose one,
        /// as the single-element list the channel expects. It is borrowed
        /// rather than rebuilt because the harness applies an offer only when
        /// it matches what the harness proposed. A reshaped offer would be a
        /// rule the operator was told was saved and was not.
        #[serde(rename = "updatedPermissions", skip_serializing_if = "Option::is_none")]
        updated_permissions: Option<&'a [serde_json::Value; 1]>,
    },
    /// The tool does not run. `message` is the only text that reaches the
    /// model, so it alone distinguishes a decline, an answer and an expiry
    /// (`DECLINED_MESSAGE`, `ANSWER_PREFIX`, `EXPIRED_MESSAGE`).
    Deny { message: String },
}

/// The envelope the harness reads a decision from. `success` means the
/// transport handled the request, not that the operator approved. The
/// decision is entirely in `response`.
#[derive(Serialize)]
struct ControlResponse<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    response: ResponseEnvelope<'a>,
}

#[derive(Serialize)]
struct ResponseEnvelope<'a> {
    subtype: &'static str,
    /// The harness's own id. A decision that does not carry it back does not
    /// release the pending request.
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
    // One match maps the four decisions to the two behaviours, so the decisions
    // that let a tool run are all in one place.
    let response = match decision {
        Decision::Allow { suggestion } => PermissionResponse::Allow {
            updated_input: input,
            updated_permissions: suggestion.as_ref().map(std::array::from_ref),
        },
        Decision::Declined => PermissionResponse::Deny {
            message: DECLINED_MESSAGE.to_string(),
        },
        // The answer, then the operator's note about the whole card, labelled
        // and on its own line. Appended without a label, the note would read
        // as more of the answer to the questions.
        //
        // A note may arrive with no answer, so the reply is tested for
        // blankness here. `ANSWER_PREFIX` followed by nothing would tell the
        // model the operator answered with nothing, which did not happen. The
        // control plane refuses an empty reply with no note before it reaches
        // this function, because an answer with neither words nor a note is a
        // malfunction, not a decision. The last arm therefore never receives
        // an empty reply.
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
    // `to_value` cannot fail here: every field is a string, a borrowed
    // `serde_json::Value` parsed from JSON, or a one-element list of one.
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
        // The control channel carries more than permissions. Anything else must
        // pass to the trace unchanged rather than become a card nobody can
        // answer.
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
        // A card whose payload does not match the shape its tool name implies
        // must still be answerable, showing the raw input, rather than render
        // as nothing.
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

    #[test]
    fn a_request_suppressing_always_allow_stores_no_suggestions() {
        let sugg = serde_json::json!([
            { "type": "addRules", "rules": [{ "toolName": "Bash" }], "behavior": "allow", "destination": "localSettings" }
        ]);
        let parse = |flag: Option<bool>| {
            let mut v = permission_request();
            v["request"]["permission_suggestions"] = sugg.clone();
            if let Some(f) = flag {
                v["request"]["suppress_always_allow_rule"] = f.into();
            }
            parse_control_request(&v).expect("a request").suggestions
        };
        assert!(parse(Some(true)).is_empty());
        assert_eq!(serde_json::Value::from(parse(Some(false))), sugg);
        assert_eq!(serde_json::Value::from(parse(None)), sugg);
    }

    /// The word a card is serialized under, as a match with no catch-all. A
    /// new variant does not compile without a line here, and
    /// `every_card_arrives_under_its_own_word_with_the_fields_it_is_drawn_from`
    /// checks the bytes the phone reads for each word. The phone draws the
    /// card from this word alone, and a word it has no branch for renders as
    /// nothing on the screen where a person grants authority.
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
        // because one is provided automatically. This client provides it, so
        // every question from that tool accepts typed words. Without the flag
        // the operator can only tap a label the model wrote.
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
        // from, so these names are wire format: the app's view type is written
        // against them. The round trip is checked too, because a held request
        // is written to the pending store as this JSON and read back by the
        // process that answers it. A name that only serializes comes back
        // after a restart as a request nobody can answer.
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
                // A credential question, the only exemplar whose bytes carry
                // `is_secret`. The flag serializes only when true, so every
                // other question card keeps the bytes enrolled devices already
                // read.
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
        // The permission channel has no answer field. The deny message is the
        // only text that reaches the model, so it states that it carries an
        // answer.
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
        // Compares the whole envelope rather than one field, because an allow
        // is the only response that carries more than words. The harness
        // applies an offer only when it equals what the harness proposed, so
        // the offer's nesting is checked as well as its contents.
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
        // This channel carries everything in one string, so the note cannot be
        // structurally separate from the answer. It is labelled separately
        // instead, or a note about the whole card would read as more of the
        // answer.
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
        assert!(
            message.starts_with(&format!("{ANSWER_PREFIX}Postgres, Later")),
            "{message}"
        );
    }

    #[test]
    fn a_note_with_no_answer_beside_it_does_not_introduce_an_answer_that_is_not_there() {
        // A card whose every question offers options can be returned with only a note
        // rejecting all options, without selecting an unintended option. The ordinary
        // prefix would announce an answer and make the empty text after it read as that
        // answer, so a note alone must use the note-only prefix.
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
        // Blankness is measured as the control plane measures it, after
        // trimming. A whitespace reply beside a note is the note-only case, and
        // announcing an answer for it would introduce nothing.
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
        // The note label is a sentence the model reads, so it must not appear
        // on an answer with no note.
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
        // All three refusals are sent as a deny, an answer included, because
        // the channel has no answer field. Comparing the whole envelope makes a
        // deny that gained an `updatedInput`, which would let a tool run on the
        // operator's reply, fail here.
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
        // Declines, answers and expiries all use a deny response, so the message text
        // must distinguish refusal, a supplied answer and absence. Confusing expiry with
        // decline causes the model to retry prohibited work, and treating an answer as
        // decline prevents the model from using that answer.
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
        // Each message also names its case in words, since the words are all
        // the model receives.
        assert!(declined.contains("declined"), "{declined}");
        assert!(answered.starts_with(ANSWER_PREFIX), "{answered}");
        assert!(expired.contains("expired"), "{expired}");
    }
}
