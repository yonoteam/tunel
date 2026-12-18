//! Generate lifecycle-word and trace-body conformance vectors under the
//! contract in `crates/proto/tests/vectors/README.md`. This generator owns
//! every JSON file in `crates/proto/tests/vectors/tunel-cp/` and rejects
//! unexpected files there. Vector data, manifests and ordering are local
//! to each generator. JSON mutation helpers come from `proto::testing::vectors`.
//!
//! Generate here because `tunel-cp` depends on `proto`, which cannot import
//! the lifecycle, transcript and approval types defined in this crate.
//! Construct and serialize Rust values as exemplars. Derive field removal,
//! retyping, null, empty-string and surplus-field cases at every path.
//! Measure Rust verdicts with the type's reader. Declare structural cases
//! that field mutation cannot express, such as a wrong subtype namespace
//! or the registry refusal representation substituted for wire data.
//!
//! Omit `fault` because these readers define no closed runtime refusal
//! vocabulary. Trace bodies have no distinguishing frame kind: dispatch
//! uses body `type` and `subtype`, and `kinds` stays empty. The lifecycle-word
//! suite also has no distinguishing kind. TypeScript readers route by shape
//! name. For traces, acceptance means structured rendering and rejection
//! means raw rendering, preserving unfamiliar records for inspection.
//!
//! A suite's `sides` claims a reader for every shape in that file. Keep
//! `decision` and `approval_request` Rust-only: the phone sends action
//! `decline`, not decision `declined`, and receives `request_record`'s
//! projection rather than the pending request's `tool_use_id` and full `input`.
//! The stored request has no trace `type` or `subtype`.
//!
//! Preserve distinct expiry and decline words and model messages. An expiry
//! must tell the model the operator is away, not that permission was denied.
//! Imported boundary variants separate failure reasons from unreadable-line
//! counts. Serialization omits unused `unanswered`, `tunel_origin` and
//! `unreadable_lines` fields. Activity states use kebab-case while Tunel
//! trace subtypes use snake_case. Mixing namespaces prevents recognition.
//!
//! Regenerate with:
//!
//! ```text
//! TUNEL_UPDATE_VECTORS=1 cargo test -p tunel-cp --test vectors
//! ```
//!
//! Review the resulting diff because vector changes alter the recorded
//! protocol contract.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use proto::link::{RefusalReason, RefusedCommand};
use proto::payload::NativeState;
use proto::testing::vectors::{label, walk, with, with_surplus, without, wrong_type};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use tunel_cp::approval::{
    control_response, ApprovalCard, ApprovalOption, ApprovalQuestion, ApprovalRequest, Decision,
    DECLINED_MESSAGE, EXPIRED_MESSAGE,
};
use tunel_cp::lifecycle::{
    self, Event, MarkDetail, MarkKind, MarkerBody, RecordKind, ResidentState,
};
use tunel_cp::testing::{
    Boundary, ImportedBoundary, ImportedItem, ImportedKind, ImportedRecord, Origin, Role, Source,
    UnreadableCause,
};

/// Change the shared format version when vector readers must change.
/// The contract is `crates/proto/tests/vectors/README.md`.
const FORMAT: &str = "tunel-vectors/1";

/// The generator path recorded in every file to identify its schema source.
const GENERATOR: &str = "crates/tunel-cp/tests/vectors.rs";

/// Declare both sides only for suites the phone also reads.
const RUST: &str = "rust";
const TS: &str = "ts";
const BOTH: [&str; 2] = [RUST, TS];

/// Each generator uses one directory so file ownership does not require sharing
/// file lists across generators.
const OWNED_DIR: &str = "tunel-cp";

/// The surplus-field spelling matches the other generator's so the mutation is
/// recognizable without decoding case ids.
const SURPLUS_FIELD: &str = "a_field_from_a_later_server";

/// Fix timestamps so regenerated files do not differ with wall-clock time.
const WHEN: u64 = 1_786_713_766_236;

#[derive(Serialize)]
struct Suite {
    format: &'static str,
    suite: &'static str,
    generator: &'static str,
    surface: &'static str,
    /// The subjects are JSON values because these bodies do not require
    /// byte-exact signature verification.
    subject: &'static str,
    signed: bool,
    /// Specify unknown-field policy per surface rather than for the whole protocol.
    unknown_fields: &'static str,
    sides: Vec<&'static str>,
    /// Declare reader disagreements and their reasons only for suites
    /// with readers on both sides.
    asymmetries: Vec<Value>,
    shapes: BTreeMap<&'static str, ShapeInfo>,
    cases: Vec<Case>,
}

#[derive(Serialize)]
struct ShapeInfo {
    /// The list is empty because routing uses shape names rather than frame
    /// kinds. Trace body readers distinguish `type` and `subtype` within
    /// `trace` frames.
    kinds: Vec<&'static str>,
    note: &'static str,
}

#[derive(Serialize)]
struct Case {
    id: String,
    shape: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mutation: Option<Mutation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'static str>,
    input: Input,
    verdict: BTreeMap<&'static str, Verdict>,
}

#[derive(Serialize)]
struct Mutation {
    op: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    what: Option<&'static str>,
}

#[derive(Serialize, Clone)]
struct Input {
    json: Value,
}

#[derive(Serialize, PartialEq, Eq, Debug)]
struct Verdict {
    outcome: &'static str,
    /// Omit when no closed refusal vocabulary exists, as the format requires.
    #[serde(skip_serializing_if = "Option::is_none")]
    fault: Option<&'static str>,
}

impl Input {
    fn new(json: Value) -> Self {
        Self { json }
    }

    /// Canonical JSON string used only for case deduplication.
    fn key(&self) -> String {
        self.json.to_string()
    }
}

/// Measured Rust and declared TypeScript verdicts share outcome spellings to
/// prevent differences caused by typos.
const ACCEPT: &str = "accept";
const REJECT: &str = "reject";

type Probe = Box<dyn Fn(&Value) -> bool>;

/// The probe uses the type's `Deserialize` implementation. Production reloads
/// `ApprovalRequest` from the pending store, so a serialization-only check
/// would miss requests that become unanswerable after restart. For trace
/// bodies, deserialization checks the declared Rust shape while the phone is
/// the production reader.
fn reads<T: DeserializeOwned>() -> Probe {
    Box::new(|value: &Value| serde_json::from_value::<T>(value.clone()).is_ok())
}

struct ShapeSpec {
    name: &'static str,
    note: &'static str,
    exemplars: Vec<(&'static str, Value)>,
    probe: Probe,
    /// Structural cases cannot be derived by mutating an exemplar field.
    structural: Vec<(&'static str, Value)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum LifecycleExecutionKind {
    Independent,
    Native,
}

#[derive(Deserialize)]
struct LifecycleStateWord {
    execution_kind: LifecycleExecutionKind,
    state: String,
}

fn lifecycle_state_shapes() -> Vec<ShapeSpec> {
    let mut exemplars = Vec::new();
    for state in ResidentState::ALL {
        let name = match state {
            ResidentState::Starting => "independent.starting",
            ResidentState::Running => "independent.running",
            ResidentState::HandingOff => "independent.handing-off",
            ResidentState::HandedOff => "independent.handed-off",
            ResidentState::Stopped => "independent.stopped",
            ResidentState::Reconfiguring => "independent.reconfiguring",
            ResidentState::Unreachable => "independent.unreachable",
        };
        exemplars.push((
            name,
            json!({"execution_kind": "independent", "state": state.as_wire()}),
        ));
    }
    for state in NativeState::ALL {
        let name = match state {
            NativeState::Discovered => "native.discovered",
            NativeState::Running => "native.running",
            NativeState::Cancelling => "native.cancelling",
            NativeState::Completed => "native.completed",
            NativeState::Cancelled => "native.cancelled",
            NativeState::Failed => "native.failed",
            NativeState::Unknown => "native.unknown",
            NativeState::Detached => "native.detached",
        };
        exemplars.push((
            name,
            json!({"execution_kind": "native", "state": state.as_wire()}),
        ));
    }
    for (kind, name) in [
        ("independent", "independent.future-state"),
        ("native", "native.future-state"),
    ] {
        exemplars.push((
            name,
            json!({"execution_kind": kind, "state": "future-state"}),
        ));
    }
    vec![ShapeSpec {
        name: "lifecycle_state_word",
        note: "a closed execution kind and an open non-empty lifecycle state word",
        exemplars,
        probe: Box::new(|value| {
            if !value.is_object() || !value.get("execution_kind").is_some_and(Value::is_string) {
                return false;
            }
            serde_json::from_value::<LifecycleStateWord>(value.clone()).is_ok_and(|word| {
                let _kind = word.execution_kind;
                !word.state.is_empty()
            })
        }),
        structural: vec![
            (
                "independent.positional_array",
                json!(["independent", "running"]),
            ),
            (
                "independent.object_kind",
                json!({"execution_kind": {"independent": null}, "state": "running"}),
            ),
        ],
    }]
}

#[test]
fn lifecycle_word_refuses_positional_array() {
    let shape = lifecycle_state_shapes().pop().unwrap();
    assert!(!(shape.probe)(&json!(["independent", "running"])));
}

#[test]
fn lifecycle_word_refuses_object_kind() {
    let shape = lifecycle_state_shapes().pop().unwrap();
    assert!(!(shape.probe)(
        &json!({"execution_kind": {"independent": null}, "state": "running"})
    ));
}

fn marker(kind: MarkKind, reason: Option<&str>) -> Value {
    MarkerBody::of(kind, WHEN, reason.map(str::to_string)).to_body()
}

/// Obtain the `ConnectionRefused` mark and reason from the lifecycle table
/// instead of duplicating the server's explanation.
fn the_one_mark_with_an_account() -> (MarkKind, Option<&'static str>) {
    let mark = lifecycle::mark(
        ResidentState::Starting,
        &Event::ConnectionRefused,
        ResidentState::Stopped,
    )
    .expect("a refused connection owes a mark");
    (mark.kind, mark.reason)
}

/// Cover every refused-command and reason word by cycling the shorter list.
/// An exhaustive cross-product is unnecessary for independent word lookup.
/// Keep trace exemplars here and control-frame exemplars in the proto
/// generator: the app reads control refusals through `parseRefused` and
/// `model/refusals.ts`, and trace refusals through `model/trace-rows.ts`. Coverage of
/// one reader does not establish coverage of the other. Each generator
/// owns its data because one cannot import another's integration-test binary.
fn refusal_pairs() -> Vec<(&'static str, RefusedCommand, RefusalReason)> {
    let commands = RefusedCommand::ALL;
    let reasons = RefusalReason::ALL;
    (0..commands.len().max(reasons.len()))
        .map(|i| {
            let command = commands[i % commands.len()];
            let because = reasons[i % reasons.len()];
            // Keep generated exemplar names for the process lifetime because
            // shape specifications require `&'static str`.
            let name: &'static str =
                Box::leak(format!("{}_{}", command.as_wire(), because.as_wire()).into_boxed_str());
            (name, command, because)
        })
        .collect()
}

fn marker_shapes() -> Vec<ShapeSpec> {
    let (accounted, account) = the_one_mark_with_an_account();
    let refusals = refusal_pairs()
        .into_iter()
        .map(|(name, command, because)| {
            (name, marker(MarkKind::Refused { command, because }, None))
        })
        .collect::<Vec<_>>();
    vec![ShapeSpec {
        name: "marker",
        note: "the control plane's own lifecycle vocabulary: eight subtypes, of which one carries \
               the two machine words of a refusal and one carries a sentence this server wrote. \
               The refusal subtype carries one exemplar per word of each of the two closed sets \
               it is minted from, because the phone reads both through tables of its own",
        exemplars: [
            ("picked_up", marker(MarkKind::PickedUp, None)),
            ("resumed", marker(MarkKind::Resumed, None)),
            ("interrupted", marker(MarkKind::Interrupted, None)),
            ("handed_off", marker(MarkKind::HandedOff, None)),
            ("stopped", marker(MarkKind::Stopped, None)),
            ("exited", marker(MarkKind::Exited, None)),
            ("unreachable", marker(MarkKind::Unreachable, None)),
            // The wire flattens command and reason beside `subtype`. Test the
            // registry's nested representation separately as an invalid wire shape.
            (
                "refused",
                marker(
                    MarkKind::Refused {
                        command: RefusedCommand::ApprovalResponse,
                        because: RefusalReason::UnknownField,
                    },
                    None,
                ),
            ),
            // Use the table's `ConnectionRefused` reason to distinguish an
            // unverified launch connection from other stopped outcomes.
            ("stopped_with_an_account", marker(accounted, account)),
        ]
        .into_iter()
        .chain(refusals)
        .collect(),
        probe: reads::<MarkerBody>(),
        structural: vec![
            (
                // The registry uses external enum tagging for local persistence.
                // The phone's trace reader does not accept that nested representation.
                "the_registry_files_nested_refusal",
                json!({
                    "type": "tunel",
                    "refused": { "command": "approval_response", "because": "unknown_field" },
                    "state_since": WHEN,
                }),
            ),
            (
                // Activity states use kebab-case, whereas trace subtypes use snake_case.
                "a_kebab_case_state_word_as_a_subtype",
                json!({ "type": "tunel", "subtype": "handed-off", "state_since": WHEN }),
            ),
            (
                // Imported boundaries use a separate subtype namespace.
                "a_subtype_from_the_imported_vocabulary",
                json!({ "type": "tunel", "subtype": "keyboard_resume", "state_since": WHEN }),
            ),
            (
                // The body `type` selects the Tunel or harness record reader.
                "a_harness_records_kind",
                json!({ "type": "assistant", "subtype": "stopped", "state_since": WHEN }),
            ),
            (
                // Numeric subtypes deserialize by variant ordinal: 4 selects the fifth
                // variant. The phone does not render that number as a marker. Record
                // the actual reader behavior, since enum reordering changes its meaning
                // even though the writer never emits a numeric subtype.
                "a_subtype_given_as_a_variant_ordinal",
                json!({ "type": "tunel", "subtype": 4, "state_since": WHEN }),
            ),
            (
                // Reject inherited `Object.prototype` names as marker table entries.
                // Otherwise lookup could select a function instead of a declared marker.
                // Include explicit bytes to check agreement across both readers.
                "a_subtype_from_the_prototype_chain",
                json!({ "type": "tunel", "subtype": "toString", "state_since": WHEN }),
            ),
            (
                "a_record_type_from_the_prototype_chain",
                json!({ "type": "toString", "subtype": "stopped", "state_since": WHEN }),
            ),
            (
                // The writer cannot attach refusal fields to a stopped variant, but
                // the reader may tolerate and discard surplus fields. Measure that
                // difference rather than inferring rejection from the type's fields.
                "refusal_words_on_a_lifecycle_mark",
                json!({
                    "type": "tunel",
                    "subtype": "stopped",
                    "command": "stop",
                    "because": "missing_field",
                    "state_since": WHEN,
                }),
            ),
        ],
    }]
}

fn imported(role: Role, typed: bool, unanswered: bool) -> Value {
    let word = match role {
        Role::User => "user",
        Role::Assistant => "assistant",
    };
    serde_json::to_value(ImportedRecord {
        kind: ImportedKind::Imported,
        source: Source::Terminal,
        role,
        at: WHEN,
        message: json!({ "role": word, "content": [{ "type": "text", "text": "said" }] }),
        // Use the same operator-origin marker as `deliver_chat` only for
        // text typed by a person.
        tunel_origin: typed.then_some(Origin::Operator),
        unanswered,
    })
    .expect("an imported record is plain JSON data")
}

/// A resumed Codex thread's item, carried whole where a transcript record
/// carries a `message`.
fn imported_item(item: Value, typed: bool, unanswered: bool) -> Value {
    serde_json::to_value(ImportedItem {
        kind: ImportedKind::Imported,
        source: Source::Terminal,
        at: WHEN,
        item,
        tunel_origin: typed.then_some(Origin::Operator),
        unanswered,
    })
    .expect("an imported item is plain JSON data")
}

fn boundary(boundary: Boundary) -> Value {
    serde_json::to_value(ImportedBoundary {
        kind: ImportedKind::Imported,
        source: Source::Terminal,
        boundary,
        at: WHEN,
    })
    .expect("an imported boundary is plain JSON data")
}

fn imported_shapes() -> Vec<ShapeSpec> {
    vec![
        ShapeSpec {
            name: "imported_record",
            note: "what was said at a keyboard while the tunnel was not watching; \
                   `\"type\": \"imported\"` is its own kind, not a witnessed kind with a label \
                   added, and the two markers it can carry are omitted rather than written false",
            exemplars: vec![
                ("said", imported(Role::Assistant, false, false)),
                ("typed", imported(Role::User, true, false)),
                // No assistant reply was persisted before the session stopped.
                // This differs from a persisted reply lost during delivery.
                ("dangling", imported(Role::User, true, true)),
            ],
            probe: reads::<ImportedRecord>(),
            structural: vec![
                (
                    // The imported kind explicitly distinguishes transcript backfill
                    // from witnessed records. Its single-variant type prevents writing
                    // a witnessed kind through this constructor.
                    "a_witnessed_kind",
                    json!({
                        "type": "tunel", "source": "terminal", "role": "user",
                        "at": WHEN, "message": {},
                    }),
                ),
                (
                    // Import status does not make source open-ended. Require a declared source.
                    "a_source_nothing_declares",
                    json!({
                        "type": "imported", "source": "phone", "role": "user",
                        "at": WHEN, "message": {},
                    }),
                ),
            ],
        },
        ShapeSpec {
            name: "imported_item",
            note: "what was done at a keyboard in a Codex thread the tunnel picked up again; \
                   the harness's own item is carried whole in place of a message, because a \
                   command or a file change has no role",
            exemplars: vec![
                (
                    "said",
                    imported_item(
                        json!({ "type": "agentMessage", "id": "i1", "text": "said" }),
                        false,
                        false,
                    ),
                ),
                (
                    "typed",
                    imported_item(
                        json!({
                            "type": "userMessage", "id": "u1",
                            "content": [{ "type": "text", "text": "typed" }]
                        }),
                        true,
                        true,
                    ),
                ),
            ],
            probe: reads::<ImportedItem>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "imported_boundary",
            note: "the edge of a held period: the sentence that explains everything under it, or \
                   the note that stands where the words would have been — and neither can carry \
                   the other's field",
            exemplars: vec![
                (
                    // Omit `unreadable_lines` when the whole transcript parsed, instead
                    // of serializing an explicit zero.
                    "keyboard_resume",
                    boundary(Boundary::KeyboardResume {
                        unreadable_lines: 0,
                    }),
                ),
                (
                    "keyboard_resume_partly_read",
                    boundary(Boundary::KeyboardResume {
                        unreadable_lines: 3,
                    }),
                ),
                (
                    // A transcript past the read bound names its size as the
                    // cause, and keeps the prose for an older app and the log.
                    "unreadable_too_large",
                    boundary(Boundary::Unreadable {
                        reason: "the transcript is past the size this will read".into(),
                        cause: Some(UnreadableCause::TooLarge),
                    }),
                ),
                (
                    // Every other failed transcript read carries the generic cause.
                    "unreadable_other",
                    boundary(Boundary::Unreadable {
                        reason: "the transcript could not be read".into(),
                        cause: Some(UnreadableCause::Unreadable),
                    }),
                ),
                (
                    // A record already in a trace store from a control plane that
                    // wrote no cause: the reader must still show the note.
                    "unreadable_from_an_older_control_plane",
                    boundary(Boundary::Unreadable {
                        reason: "the transcript could not be found".into(),
                        cause: None,
                    }),
                ),
            ],
            probe: reads::<ImportedBoundary>(),
            structural: vec![
                (
                    // The typed `KeyboardResume` variant cannot emit a failure reason.
                    // Measure how its reader treats those surplus bytes anyway.
                    "a_keyboard_resume_claiming_a_failures_reason",
                    json!({
                        "type": "imported", "source": "terminal",
                        "subtype": "keyboard_resume", "at": WHEN,
                        "reason": "the transcript could not be found",
                    }),
                ),
                (
                    // An `Unreadable` boundary cannot emit a count of lines parsed
                    // from a transcript that could not be opened.
                    "an_unreadable_reporting_lines_it_never_read",
                    json!({
                        "type": "imported", "source": "terminal",
                        "subtype": "unreadable", "at": WHEN, "unreadable_lines": 3,
                    }),
                ),
                (
                    // A cause word a later server may invent. Rust's closed
                    // enum rejects it; the phone accepts it and draws the
                    // generic line.
                    "a_later_word",
                    json!({
                        "type": "imported", "source": "terminal",
                        "subtype": "unreadable", "at": WHEN,
                        "reason": "the transcript could not be read",
                        "cause": "a_later_word",
                    }),
                ),
                (
                    // Reject prototype-chain names in the boundary subtype lookup,
                    // which must select a declared boundary rather than an inherited function.
                    "a_subtype_from_the_prototype_chain",
                    json!({
                        "type": "imported", "source": "terminal",
                        "subtype": "toString", "at": WHEN,
                    }),
                ),
                (
                    // Keep imported boundaries separate from lifecycle transitions
                    // performed by the control plane.
                    "a_subtype_from_the_lifecycle_vocabulary",
                    json!({
                        "type": "imported", "source": "terminal",
                        "subtype": "picked_up", "at": WHEN,
                    }),
                ),
                // Do not duplicate the missing-subtype case: field derivation already
                // produces it as `keyboard_resume.remove.subtype`.
            ],
        },
    ]
}

/// The helper shares the permission card value across card and stored-request
/// exemplars so those suites cannot construct different base cards.
fn permission_card() -> ApprovalCard {
    ApprovalCard::Permission {
        input: json!({ "command": "echo hi", "description": "Say hi" }),
    }
}

/// The card has its own suite because the phone reads it, unlike the complete
/// stored approval request.
fn approval_card_shapes() -> Vec<ShapeSpec> {
    let permission = permission_card();
    vec![ShapeSpec {
        name: "approval_card",
        note: "the three words the one screen whose text talks a person into granting \
                   authority is drawn from; the app has a branch per word and nothing for a \
                   fourth",
        exemplars: vec![
            ("permission", card(&permission)),
            (
                "plan",
                card(&ApprovalCard::Plan {
                    plan: "# Steps\n\n1. do it".into(),
                }),
            ),
            (
                "question",
                card(&ApprovalCard::Question {
                    questions: vec![ApprovalQuestion {
                        // The client offers free text for both harnesses. Leave this
                        // card-owned flag false without copying a model-provided flag.
                        is_other: false,
                        header: "Indentation".into(),
                        question: "Tabs or spaces?".into(),
                        multi_select: true,
                        options: vec![ApprovalOption {
                            label: "Tabs".into(),
                            description: "Tab characters".into(),
                        }],
                        is_secret: false,
                    }],
                }),
            ),
            (
                // Both flags are omitted when false, so the exemplar above sets
                // neither and no mutation of them would be generated without this.
                "question_typed_and_secret",
                card(&ApprovalCard::Question {
                    questions: vec![
                        ApprovalQuestion {
                            is_other: true,
                            header: "Branch".into(),
                            question: "Which branch?".into(),
                            multi_select: false,
                            options: vec![ApprovalOption {
                                label: "main".into(),
                                description: "The default branch".into(),
                            }],
                            is_secret: false,
                        },
                        ApprovalQuestion {
                            is_other: false,
                            header: "Token".into(),
                            question: "Paste the token".into(),
                            multi_select: false,
                            options: vec![],
                            is_secret: true,
                        },
                    ],
                }),
            ),
        ],
        probe: reads::<ApprovalCard>(),
        structural: vec![
            ("a_fourth_card_word", json!({ "card": "diff", "input": {} })),
            ("no_card_word", json!({ "input": {} })),
        ],
    }]
}

/// Stored requests and internal decisions are Rust-only shapes.
/// The phone receives their projections, not these serialized values.
fn approval_broker_shapes() -> Vec<ShapeSpec> {
    let permission = permission_card();
    vec![
        ShapeSpec {
            name: "approval_request",
            note: "the card and everything around it, which is also what a control plane reads \
                   back out of the pending store after a restart — a name that only serializes is \
                   a card that comes back unanswerable",
            exemplars: vec![(
                "permission",
                serde_json::to_value(ApprovalRequest {
                    request_id: "req-1".into(),
                    tool_use_id: Some("toolu_1".into()),
                    tool_name: "Bash".into(),
                    display_name: "Bash".into(),
                    description: Some("Say hi".into()),
                    reason: Some("rule".into()),
                    card: permission.clone(),
                    // Preserve the harness's suggestion exactly. It applies only an
                    // unchanged offered rule, so reshaping it could report an approval
                    // that never installed the proposed rule.
                    suggestions: vec![json!({ "type": "rule", "rule": "Bash(echo:*)" })],
                    input: json!({ "command": "echo hi", "description": "Say hi" }),
                })
                .expect("an approval request is strings and parsed JSON"),
            )],
            probe: reads::<ApprovalRequest>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "decision",
            note: "the four answers, as the closed set they are minted from — an expiry is a \
                   separate word from a decline because the operator being away is not the \
                   operator saying no",
            exemplars: vec![
                ("allow", decision(&Decision::Allow { suggestion: None })),
                (
                    "allow_with_the_harness_own_offer",
                    decision(&Decision::Allow {
                        suggestion: Some(json!({ "type": "rule", "rule": "Bash(echo:*)" })),
                    }),
                ),
                ("declined", decision(&Decision::Declined)),
                (
                    "answer",
                    decision(&Decision::Answer {
                        reply: "the second one".into(),
                        note: None,
                    }),
                ),
                // Expiry tells the model to stop and wait, rather than interpreting
                // the operator's absence as a decline and trying an alternative.
                ("expired", decision(&Decision::Expired)),
            ],
            probe: reads::<Decision>(),
            structural: vec![
                (
                    // The device action is `decline`, but the internal decision is
                    // `declined`. The handler maps them, and the decision reader must
                    // not accept the action spelling as a stored outcome.
                    "the_action_word_a_device_sends",
                    json!({ "decision": "decline" }),
                ),
                (
                    "an_expiry_under_another_spelling",
                    json!({ "decision": "expire" }),
                ),
            ],
        },
    ]
}

fn card(card: &ApprovalCard) -> Value {
    serde_json::to_value(card).expect("a card is plain JSON data")
}

fn decision(decision: &Decision) -> Value {
    serde_json::to_value(decision).expect("a decision is plain JSON data")
}

/// Deduplicate JSON inputs within each shape. Different exemplars can
/// derive identical values, such as a partial-read boundary with its count
/// removed and the complete-read boundary.
fn push(case: Case, seen: &mut BTreeSet<String>, cases: &mut Vec<Case>) {
    if seen.insert(case.input.key()) {
        cases.push(case);
    }
}

struct SuiteSpec {
    suite: &'static str,
    surface: &'static str,
    /// A side must have a reader for every shape in its suite. Separate
    /// shapes absent from that language into another suite.
    sides: Vec<&'static str>,
    shapes: Vec<ShapeSpec>,
}

/// Declare TypeScript differences here because this process cannot execute
/// `model/trace-rows.ts`. The PWA vector test runs the real app readers and checks
/// each declared verdict and asymmetry. Coverage tests also reject rows
/// that no generated case exercises.
/// Use one row per shape/path, as required by the asymmetry keys. Narrow
/// `ops` when readers differ for only some mutations at that path.
struct Divergence {
    shape: &'static str,
    /// The path is a JSON pointer for field faults. Structural faults use
    /// `None` and identify `what`, serializing the path as whole-shape `*`.
    path: Option<&'static str>,
    /// An empty list covers every mutation at this path. Specify only
    /// divergent operations: a lookup may accept an empty word but reject
    /// a missing one.
    ops: &'static [&'static str],
    what: Option<&'static str>,
    /// The verdict is `accept` for structured rendering and `reject` for raw
    /// rendering.
    ts: &'static str,
    why: &'static str,
}

impl Divergence {
    fn covers(&self, mutation: Option<&Mutation>) -> bool {
        let Some(mutation) = mutation else {
            // Exemplars must agree across readers so the phone can render
            // every record shape the server emits.
            return false;
        };
        match (self.path, self.what) {
            (Some(path), _) => {
                mutation.path.as_deref() == Some(path)
                    && (self.ops.is_empty() || self.ops.contains(&mutation.op))
            }
            (None, Some(what)) => mutation.what == Some(what),
            (None, None) => false,
        }
    }
}

/// Reader differences were identified by running generated vectors
/// through the app. Rust declares the writer's shape and often requires
/// metadata the app can omit without losing the record. The app instead
/// parses message contents that Rust retains as opaque JSON. Numeric
/// subtype parsing also differs, as recorded in the table.
const DIVERGES: &[Divergence] = &[
    Divergence {
        shape: "marker",
        path: Some("/state_since"),
        ops: &[],
        what: None,
        ts: ACCEPT,
        why: "a mark's whole content on the phone is its subtype, so an unreadable time costs the \
              clock reading and not the account of the boundary — the row falls back to the \
              frame's own stamp. The writer requires it, because a writer that omits it is broken",
    },
    Divergence {
        shape: "marker",
        path: Some("/reason"),
        ops: &["retype"],
        what: None,
        ts: ACCEPT,
        why: "the same balance one field along: a `reason` that is not a string costs the control \
              plane's account of a transition nobody chose, and the mark is still drawn",
    },
    Divergence {
        shape: "marker",
        path: Some("/command"),
        ops: &["empty"],
        what: None,
        ts: ACCEPT,
        why: "a refusal's two words are matched against tables that fall back rather than quote, \
              so a word this build has never heard of — an empty one included — reads as \"A \
              command was refused.\". That is what lets a phone draw a refusal a later server \
              invents a word for, and it is why the sender's own text never reaches a screen. A word that is not a string at all is a different matter and refused by \
              both",
    },
    Divergence {
        shape: "marker",
        path: Some("/because"),
        ops: &["empty"],
        what: None,
        ts: ACCEPT,
        why: "the same rule for the second word: the sentence after \"was refused.\" is composed from \
              this app's own tables, never from the record's text",
    },
    Divergence {
        shape: "marker",
        path: Some("/subtype"),
        ops: &["retype"],
        what: None,
        ts: REJECT,
        why: "a subtype given as a number selects a variant by its position here, so `7` reads \
              back as `refused`; the phone matches words against a table and draws a record whose \
              subtype is not a word as raw — visible, unstyled and complete",
    },
    Divergence {
        shape: "marker",
        path: None,
        ops: &[],
        what: Some("a_subtype_given_as_a_variant_ordinal"),
        ts: REJECT,
        why: "the same thing stated as bytes nobody writes: `{\"subtype\": 4}` is the fifth word \
              here and no word at all on the phone. The phone is the stricter reader in this one \
              direction, which is the direction that keeps an unvetted value off the screen",
    },
    Divergence {
        shape: "imported_record",
        path: Some("/at"),
        ops: &[],
        what: None,
        ts: ACCEPT,
        why: "the transcript's own time is what the row is stamped with where it is readable, and \
              the frame's time where it is not: a record read back hours after it was said is \
              still drawn, with the worse clock",
    },
    Divergence {
        shape: "imported_record",
        path: Some("/source"),
        ops: &[],
        what: None,
        ts: ACCEPT,
        why: "`source` is a field rather than an assumption and `terminal` is its one value; \
              nothing on the phone reads it, and the words it draws say terminal whatever it holds",
    },
    Divergence {
        shape: "imported_record",
        path: Some("/tunel_origin"),
        ops: &["retype", "empty"],
        what: None,
        ts: ACCEPT,
        why: "the marker is read by the presence of its one value: anything that is not \
              `operator` means the harness said it, and is collapsed as context rather than drawn \
              as the operator's own words. A malformed marker therefore falls to the safe side \
              instead of costing the record",
    },
    Divergence {
        shape: "imported_record",
        path: Some("/unanswered"),
        ops: &["retype", "null"],
        what: None,
        ts: ACCEPT,
        why: "read as `=== true` and nothing else, for the same reason: a turn is not claimed to \
              have gone unanswered on the strength of a flag this build cannot read",
    },
    // A resumed Codex thread's item follows the imported record's rules for
    // the fields the two share; the item itself is the harness's own, opaque
    // here and read only on the phone.
    Divergence {
        shape: "imported_item",
        path: Some("/at"),
        ops: &[],
        what: None,
        ts: ACCEPT,
        why: "as for `imported_record`: the row falls back to the frame's own time",
    },
    Divergence {
        shape: "imported_item",
        path: Some("/source"),
        ops: &[],
        what: None,
        ts: ACCEPT,
        why: "as for `imported_record`: nothing on the phone reads it",
    },
    Divergence {
        shape: "imported_item",
        path: Some("/tunel_origin"),
        ops: &["retype", "empty"],
        what: None,
        ts: ACCEPT,
        why: "as for `imported_record`: anything but `operator` is read as the harness's own words, the safe side",
    },
    Divergence {
        shape: "imported_item",
        path: Some("/unanswered"),
        ops: &["retype", "null"],
        what: None,
        ts: ACCEPT,
        why: "as for `imported_record`: read as `=== true` and nothing else",
    },
    Divergence {
        shape: "imported_item",
        path: Some("/item"),
        ops: &["retype", "null"],
        what: None,
        ts: REJECT,
        why: "the item rides as an opaque `serde_json::Value` and is read only on the phone, where an item that is not an object is a raw line",
    },
    Divergence {
        shape: "imported_item",
        path: Some("/item/type"),
        ops: &[],
        what: None,
        ts: REJECT,
        why: "the phone draws an item by its type word through the live Codex mapper, and an item it cannot name is a raw line",
    },
    Divergence {
        shape: "imported_item",
        path: Some("/item/text"),
        ops: &["remove", "retype", "null"],
        what: None,
        ts: REJECT,
        why: "an agent message with no text is drawn as a raw line rather than as empty words",
    },
    Divergence {
        shape: "imported_item",
        path: Some("/item/content"),
        ops: &["remove", "retype", "null"],
        what: None,
        ts: REJECT,
        why: "a user message whose content is not its blocks is a raw line",
    },
    Divergence {
        shape: "imported_item",
        path: Some("/item/content/0"),
        ops: &["remove", "retype", "null"],
        what: None,
        ts: REJECT,
        why: "same, one block down",
    },
    Divergence {
        shape: "imported_item",
        path: Some("/item/content/0/text"),
        ops: &["remove", "retype", "null"],
        what: None,
        ts: REJECT,
        why: "same, for the block's text",
    },
    Divergence {
        shape: "imported_item",
        path: Some("/item/content/0/type"),
        ops: &[],
        what: None,
        ts: REJECT,
        why: "same, for the block's type word",
    },
    // Declare message differences per path. A whole-shape row would also
    // change metadata verdicts, where strictness differs in the other direction.
    Divergence {
        shape: "imported_record",
        path: Some("/message"),
        ops: &["retype", "null"],
        what: None,
        ts: REJECT,
        why: "the message rides here as an opaque `serde_json::Value` and is parsed only on the \
              phone, into the same blocks a witnessed message is drawn from — so a message that \
              is not an object is nothing this side inspects and a raw line there",
    },
    Divergence {
        shape: "imported_record",
        path: Some("/message/content"),
        ops: &[],
        what: None,
        ts: REJECT,
        why: "same: the blocks are the phone's to read, and a record whose content is not a list \
              of them falls to the raw line rather than being drawn as somebody's words",
    },
    Divergence {
        shape: "imported_record",
        path: Some("/message/content/0"),
        // Both readers tolerate surplus object fields for additive protocol
        // evolution. Diverge only on removing, retyping or nulling this block.
        ops: &["remove", "retype", "null"],
        what: None,
        ts: REJECT,
        why: "same, one block down",
    },
    Divergence {
        shape: "imported_record",
        path: Some("/message/content/0/text"),
        ops: &["remove", "retype", "null"],
        what: None,
        ts: REJECT,
        why: "a text block with nothing readable in it is drawn raw rather than as an empty thing \
              somebody said; a block whose text is genuinely the empty string is a different \
              matter and both sides take it",
    },
    Divergence {
        shape: "imported_record",
        path: Some("/message/content/0/type"),
        ops: &[],
        what: None,
        ts: REJECT,
        why: "the block's own kind is what decides whether it is words, a tool call or a result, \
              and a block this build cannot place is shown as itself",
    },
    Divergence {
        shape: "imported_boundary",
        path: Some("/at"),
        ops: &[],
        what: None,
        ts: ACCEPT,
        why: "a boundary's whole content on the phone is its subtype, so an unreadable time costs \
              the clock reading and not the mark over the hole in the conversation",
    },
    Divergence {
        shape: "imported_boundary",
        path: Some("/source"),
        ops: &[],
        what: None,
        ts: ACCEPT,
        why: "carried and not read, exactly as on the record",
    },
    Divergence {
        shape: "imported_boundary",
        path: Some("/reason"),
        ops: &["remove", "retype", "null"],
        what: None,
        ts: ACCEPT,
        why: "the writer owes an account of why a transcript could not be read; the phone draws \
              the boundary either way, because a hole with no mark over it reads as though \
              nothing had been missed, and that is the failure the record exists to prevent",
    },
    Divergence {
        shape: "imported_boundary",
        path: Some("/cause"),
        ops: &["retype", "empty"],
        what: None,
        ts: ACCEPT,
        why: "the cause is a closed word here and a word the phone matches against a table that \
              falls back: a cause it does not know, an empty one or one that is not a string reads \
              as \"The terminal part could not be shown.\", never as itself, so the boundary is \
              drawn either way",
    },
    Divergence {
        shape: "imported_boundary",
        path: Some("/unreadable_lines"),
        ops: &["retype", "null"],
        what: None,
        ts: ACCEPT,
        why: "anything that is not a positive number is silence on the phone and never a claim: \
              the server omits the count where it read every line, and a phone must not \
              manufacture the claim it withheld",
    },
    Divergence {
        shape: "imported_boundary",
        path: None,
        ops: &[],
        what: Some("a_later_word"),
        ts: ACCEPT,
        why: "a cause word a later server invents: the closed enum here refuses it, while the \
              phone reads any other word as \"The terminal part could not be shown.\" and draws \
              the boundary",
    },
    Divergence {
        shape: "imported_boundary",
        path: None,
        ops: &[],
        what: Some("an_unreadable_reporting_lines_it_never_read"),
        ts: ACCEPT,
        why: "a boundary claiming to have counted the lines of a transcript it could not open. \
              The type has no field for it, so no site can write one; this side refuses the bytes \
              and the phone draws the boundary — and, because it reads the count wherever it \
              finds one, draws \"3 lines could not be shown.\" under a period nothing was read \
              of at all. Worth knowing before those bytes are made writable",
    },
];

fn divergence(shape: &str, mutation: Option<&Mutation>) -> Option<&'static Divergence> {
    DIVERGES
        .iter()
        .find(|d| d.shape == shape && d.covers(mutation))
}

/// Emit asymmetries only for shapes in this suite and only when it
/// claims a TypeScript reader. A single-language suite has no reader pair
/// whose disagreement it could declare.
fn asymmetries_for(shapes: &[ShapeSpec], sides: &[&'static str]) -> Vec<Value> {
    if !sides.contains(&TS) {
        return vec![];
    }
    DIVERGES
        .iter()
        .filter(|d| shapes.iter().any(|s| s.name == d.shape))
        .map(|d| {
            let (rejected, accepted) = if d.ts == ACCEPT {
                (vec![RUST], vec![TS])
            } else {
                (vec![TS], vec![RUST])
            };
            json!({
                "shape": d.shape,
                "path": d.path.unwrap_or("*"),
                "rejected_by": rejected,
                "accepted_by": accepted,
                "why": d.why,
            })
        })
        .collect()
}

fn build(spec: SuiteSpec) -> Suite {
    let sides = spec.sides.clone();
    let asymmetries = asymmetries_for(&spec.shapes, &sides);
    let mut cases: Vec<Case> = vec![];
    let mut shapes = BTreeMap::new();

    for shape in &spec.shapes {
        shapes.insert(
            shape.name,
            ShapeInfo {
                kinds: vec![],
                note: shape.note,
            },
        );
        let mut seen: BTreeSet<String> = BTreeSet::new();

        // Insert all exemplars before mutations. Mutations can equal other
        // exemplars, and deduplication must retain the exemplar identity rather
        // than classify a normal writer output as a derived fault.
        for (exemplar, value) in &shape.exemplars {
            push(
                verdict_case(
                    format!("{}.{}", shape.name, exemplar),
                    shape,
                    None,
                    None,
                    Some(shape.note),
                    Input::new(value.clone()),
                    &sides,
                ),
                &mut seen,
                &mut cases,
            );
        }

        for (exemplar, value) in &shape.exemplars {
            let id = format!("{}.{}", shape.name, exemplar);
            let mut members = vec![];
            let mut objects = vec![];
            walk(value, "", &mut members, &mut objects);

            for pointer in &members {
                let at = value.pointer(pointer).expect("a member exists").clone();
                let mut derived = vec![
                    ("remove", without(value, pointer)),
                    ("retype", with(value, pointer, wrong_type(&at))),
                ];
                if !at.is_null() {
                    derived.push(("null", with(value, pointer, Value::Null)));
                }
                // Test empty strings separately from wrong types: table lookup can
                // reject an empty word even though it is a valid string.
                if at.as_str().is_some_and(|s| !s.is_empty()) {
                    derived.push(("empty", with(value, pointer, json!(""))));
                }
                for (op, mutated) in derived {
                    push(
                        verdict_case(
                            format!("{id}.{op}.{}", label(pointer)),
                            shape,
                            Some(id.clone()),
                            Some(Mutation {
                                op,
                                path: Some(pointer.clone()),
                                what: None,
                            }),
                            None,
                            Input::new(mutated),
                            &sides,
                        ),
                        &mut seen,
                        &mut cases,
                    );
                }
            }

            for object in &objects {
                let suffix = if object.is_empty() {
                    String::new()
                } else {
                    format!(".{}", label(object))
                };
                push(
                    verdict_case(
                        format!("{id}.unknown_field{suffix}"),
                        shape,
                        Some(id.clone()),
                        Some(Mutation {
                            op: "unknown_field",
                            path: Some(object.clone()),
                            what: None,
                        }),
                        None,
                        Input::new(with_surplus(value, object, SURPLUS_FIELD)),
                        &sides,
                    ),
                    &mut seen,
                    &mut cases,
                );
            }
        }

        push(
            verdict_case(
                format!("{}.structural.not_an_object", shape.name),
                shape,
                None,
                Some(Mutation {
                    op: "structural",
                    path: None,
                    what: Some("not_an_object"),
                }),
                None,
                Input::new(json!("not-an-object")),
                &sides,
            ),
            &mut seen,
            &mut cases,
        );

        for (what, value) in &shape.structural {
            push(
                verdict_case(
                    format!("{}.structural.{what}", shape.name),
                    shape,
                    None,
                    Some(Mutation {
                        op: "structural",
                        path: None,
                        what: Some(what),
                    }),
                    None,
                    Input::new(value.clone()),
                    &sides,
                ),
                &mut seen,
                &mut cases,
            );
        }
    }

    Suite {
        format: FORMAT,
        suite: spec.suite,
        generator: GENERATOR,
        surface: spec.surface,
        subject: "json",
        signed: false,
        // Tolerate surplus fields on these unsigned surfaces so newer servers
        // can add data without a protocol-version change. A version mismatch
        // prevents trace delivery until the installed app loads the new build.
        // The server's refusal instructs the operator to force-close and reopen it.
        unknown_fields: "tolerated",
        sides,
        asymmetries,
        shapes,
        cases,
    }
}

fn verdict_case(
    id: String,
    shape: &ShapeSpec,
    from: Option<String>,
    mutation: Option<Mutation>,
    note: Option<&'static str>,
    input: Input,
    sides: &[&'static str],
) -> Case {
    let measured = if (shape.probe)(&input.json) {
        ACCEPT
    } else {
        REJECT
    };
    let mut verdict = BTreeMap::new();
    for side in sides {
        let outcome = match *side {
            RUST => measured,
            // Declare the phone's verdict here. The TypeScript test executes
            // its real reader to verify that declaration.
            _ => divergence(shape.name, mutation.as_ref())
                .map(|d| d.ts)
                .unwrap_or(measured),
        };
        verdict.insert(
            *side,
            Verdict {
                outcome,
                fault: None,
            },
        );
    }
    Case {
        id,
        shape: shape.name,
        from,
        mutation,
        note,
        input,
        verdict,
    }
}

fn suites() -> Vec<(&'static str, Suite)> {
    vec![
        (
            "lifecycle-states.json",
            build(SuiteSpec {
                suite: "tunel-cp.lifecycle-state-word",
                surface: "lifecycle words on the activity map",
                sides: BOTH.to_vec(),
                shapes: lifecycle_state_shapes(),
            }),
        ),
        (
            "trace-marker.json",
            build(SuiteSpec {
                suite: "tunel-cp.trace-marker",
                surface: "the control plane's own lifecycle marks, as one record inside a trace \
                          frame; snake_case throughout, and not the kebab-case words the activity \
                          map carries",
                sides: BOTH.to_vec(),
                shapes: marker_shapes(),
            }),
        ),
        (
            "imported.json",
            build(SuiteSpec {
                suite: "tunel-cp.imported",
                surface: "what a keyboard said while the tunnel was not watching, carried across \
                          at pick-up out of the harness's own transcript",
                sides: BOTH.to_vec(),
                shapes: imported_shapes(),
            }),
        ),
        (
            "approval-card.json",
            build(SuiteSpec {
                suite: "tunel-cp.approval-card",
                surface: "the card the phone draws, as it rides inside an approval request \
                          record — the one screen whose text talks a person into granting \
                          authority",
                sides: BOTH.to_vec(),
                shapes: approval_card_shapes(),
            }),
        ),
        (
            "approval.json",
            build(SuiteSpec {
                suite: "tunel-cp.approval",
                surface: "what a control plane holds while a card waits, and the four answers it \
                          can be given; neither shape reaches a phone in these bytes",
                sides: vec![RUST],
                shapes: approval_broker_shapes(),
            }),
        ),
    ]
}

fn vectors_dir() -> PathBuf {
    // Keep generated suites under the shared protocol-vector root so
    // consumers can discover both generators' files in one location.
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("proto")
        .join("tests")
        .join("vectors")
        .join(OWNED_DIR)
}

fn rendered(suite: &Suite) -> String {
    let mut text = serde_json::to_string_pretty(suite).expect("a suite serializes");
    text.push('\n');
    text
}

/// Compare checked-in bytes with generated output so vector files cannot
/// become independently maintained copies of the protocol.
#[test]
fn the_checked_in_vectors_are_what_the_types_generate() {
    let dir = vectors_dir();
    let built = suites();
    let updating = std::env::var_os("TUNEL_UPDATE_VECTORS").is_some();
    if updating {
        fs::create_dir_all(&dir).expect("the vector directory can be created");
    }

    let mut drifted = vec![];
    for (name, suite) in &built {
        let path = dir.join(name);
        let want = rendered(suite);
        if updating {
            fs::write(&path, &want).expect("a vector file can be written");
            continue;
        }
        match fs::read_to_string(&path) {
            Ok(found) if found == want => {}
            Ok(_) => drifted.push(format!(
                "{name} on disk differs from what the types generate"
            )),
            Err(err) => drifted.push(format!("{name} could not be read: {err}")),
        }
    }

    // Reject stale suite files after removal or rename because the other
    // language's reader would otherwise continue testing them as current data.
    let expected: BTreeSet<&str> = built.iter().map(|(name, _)| *name).collect();
    match fs::read_dir(&dir) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.ends_with(".json") && !expected.contains(name.as_str()) {
                    drifted.push(format!(
                        "{name} is on disk and this generator does not write it"
                    ));
                }
            }
        }
        Err(err) => drifted.push(format!("{} could not be listed: {err}", dir.display())),
    }

    assert!(
        drifted.is_empty(),
        "the checked-in vectors no longer match the types:\n  {}\n\
         Regenerate with `TUNEL_UPDATE_VECTORS=1 cargo test -p tunel-cp --test vectors`, \
         then read the diff: a change to it is a change to the protocol.",
        drifted.join("\n  "),
    );
}

/// The test requires both acceptance and rejection per shape. A suite-wide
/// total could conceal a shape with no negative cases.
#[test]
fn every_shape_carries_both_an_accepted_and_a_refused_exemplar() {
    for (name, suite) in suites() {
        for shape in suite.shapes.keys() {
            let mine: Vec<&Case> = suite.cases.iter().filter(|c| c.shape == *shape).collect();
            assert!(
                mine.iter()
                    .any(|c| c.verdict["rust"].outcome == "accept" && c.mutation.is_none()),
                "{name}: {shape} has no accepted exemplar",
            );
            assert!(
                mine.iter().any(|c| c.verdict["rust"].outcome == "reject"),
                "{name}: {shape} has nothing it refuses",
            );
        }
    }
}

/// The test requires every declared TypeScript divergence to cover generated
/// cases. A renamed path or over-narrow `ops` could otherwise declare an
/// asymmetry while all emitted verdicts implicitly agree. TypeScript checks
/// correctness of the verdicts themselves.
#[test]
fn every_declared_divergence_lands_on_cases_of_a_suite_the_phone_reads() {
    let built = suites();
    for row in DIVERGES {
        let mut landed = 0;
        let mut declared = false;
        for (_, suite) in &built {
            if !suite.sides.contains(&TS) {
                continue;
            }
            if suite.shapes.contains_key(row.shape) {
                declared = true;
            }
            landed += suite
                .cases
                .iter()
                .filter(|c| c.shape == row.shape && row.covers(c.mutation.as_ref()))
                .count();
        }
        assert!(
            declared,
            "{} at {:?} names a shape no suite the phone reads declares",
            row.shape,
            row.path.or(row.what),
        );
        assert!(
            landed > 0,
            "{} at {:?} covers no case at all, so it declares a disagreement about nothing",
            row.shape,
            row.path.or(row.what),
        );
    }
}

/// Case ids identify failures and reviewed inputs. JSON deduplication
/// cannot detect two distinct inputs that were accidentally assigned one id.
#[test]
fn no_two_cases_answer_to_the_same_name() {
    for (name, suite) in suites() {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for case in &suite.cases {
            assert!(
                seen.insert(case.id.as_str()),
                "{name}: {} names two different cases",
                case.id,
            );
        }
    }
}

/// Mutations can equal another exemplar, such as removing a partial
/// boundary's count to produce the complete boundary. Deduplication must
/// retain each writer-produced exemplar as an exemplar, not only as a fault
/// derived from another case. Other coverage assertions would allow either.
#[test]
fn every_exemplar_the_writer_builds_is_a_case_in_its_own_right() {
    for (file, suite) in suites() {
        let present: BTreeSet<&str> = suite
            .cases
            .iter()
            .filter(|c| c.mutation.is_none())
            .map(|c| c.id.as_str())
            .collect();
        let mut checked = 0;
        for shape in shapes_of(file) {
            for (exemplar, _) in &shape.exemplars {
                let id = format!("{}.{}", shape.name, exemplar);
                assert!(
                    present.contains(id.as_str()),
                    "{file}: {id} is a body the writer builds and is not a case of its own; \
                     a mutant of another exemplar has taken its artefact",
                );
                checked += 1;
            }
        }
        assert_eq!(
            checked,
            present.len(),
            "{file}: the exemplars in the file and the exemplars the writer builds are not the \
             same set",
        );
    }
}

/// The test requires structural cases to retain their declared identities. If
/// one duplicates a field mutation it disappears during input deduplication,
/// indicating either a redundant declaration or a misclassified fault.
#[test]
fn every_structural_fault_this_generator_declares_is_a_case_in_its_own_right() {
    for (file, suite) in suites() {
        let present: BTreeSet<&str> = suite.cases.iter().map(|c| c.id.as_str()).collect();
        for shape in shapes_of(file) {
            for (what, _) in &shape.structural {
                let id = format!("{}.structural.{what}", shape.name);
                assert!(
                    present.contains(id.as_str()),
                    "{file}: {id} is declared and is not a case; a derived mutant already \
                     produced those bytes, so the fault is covered under another name and this \
                     declaration is not what states it",
                );
            }
        }
    }
}

/// Reconstruct shape specifications to inspect the writer's exemplar set
/// independently of the generated suite's cases.
fn shapes_of(file: &str) -> Vec<ShapeSpec> {
    match file {
        "lifecycle-states.json" => lifecycle_state_shapes(),
        "trace-marker.json" => marker_shapes(),
        "imported.json" => imported_shapes(),
        "approval-card.json" => approval_card_shapes(),
        "approval.json" => approval_broker_shapes(),
        other => panic!("no shapes for {other}"),
    }
}

/// Verify each path and mutation explicitly. Total case counts could stay
/// constant if one field's coverage accidentally replaced another's.
#[test]
fn every_field_of_every_exemplar_has_a_case_per_mutation() {
    for (name, suite) in suites() {
        let ids: BTreeSet<&str> = suite.cases.iter().map(|c| c.id.as_str()).collect();
        let inputs: BTreeSet<String> = suite.cases.iter().map(|c| c.input.key()).collect();
        for case in suite.cases.iter().filter(|c| c.mutation.is_none()) {
            let value = case.input.json.clone();
            let mut members = vec![];
            let mut objects = vec![];
            walk(&value, "", &mut members, &mut objects);
            assert!(
                !members.is_empty(),
                "{name}: exemplar {} has no fields to derive from",
                case.id
            );
            for pointer in members {
                let at = value.pointer(&pointer).expect("a member").clone();
                let mut ops = vec!["remove", "retype"];
                if !at.is_null() {
                    ops.push("null");
                }
                if at.as_str().is_some_and(|s| !s.is_empty()) {
                    ops.push("empty");
                }
                for op in ops {
                    let want = format!("{}.{op}.{}", case.id, label(&pointer));
                    // Deduplication may keep this input under an earlier case id.
                    // Either identity or identical-input coverage satisfies the requirement.
                    let produced = match op {
                        "remove" => without(&value, &pointer),
                        "retype" => with(&value, &pointer, wrong_type(&at)),
                        "empty" => with(&value, &pointer, json!("")),
                        _ => with(&value, &pointer, Value::Null),
                    };
                    assert!(
                        ids.contains(want.as_str()) || inputs.contains(&Input::new(produced).key()),
                        "{name}: nothing covers {want}",
                    );
                }
            }
            for object in objects {
                let suffix = if object.is_empty() {
                    String::new()
                } else {
                    format!(".{}", label(&object))
                };
                let want = format!("{}.unknown_field{suffix}", case.id);
                assert!(
                    ids.contains(want.as_str())
                        || inputs.contains(
                            &Input::new(with_surplus(&value, &object, SURPLUS_FIELD)).key(),
                        ),
                    "{name}: nothing covers {want}",
                );
            }
        }
    }
}

/// Check surplus-field acceptance through actual verdicts, not only the
/// header policy. These unsigned surfaces permit additive fields without
/// a protocol-version change that would exclude older apps.
#[test]
fn a_field_from_a_later_server_is_tolerated_on_every_body_here() {
    for (name, suite) in suites() {
        assert_eq!(suite.unknown_fields, "tolerated", "{name}");
        let mut checked = 0;
        for case in &suite.cases {
            let Some(mutation) = &case.mutation else {
                continue;
            };
            if mutation.op != "unknown_field" || mutation.path.as_deref() != Some("") {
                continue;
            }
            assert_eq!(
                case.verdict["rust"].outcome, "accept",
                "{name}: {} contradicts the declared strictness",
                case.id,
            );
            checked += 1;
        }
        assert_eq!(
            checked,
            suite.cases.iter().filter(|c| c.mutation.is_none()).count(),
            "{name}: every exemplar carries the surplus-field case, not a sample of them",
        );
    }
}

/// Compare exemplars with `MarkDetail::SUBTYPES` rather than a duplicate
/// list. An added enum variant requires `as_subtype` to change and must
/// also gain an exemplar, without leaving obsolete words in the vectors.
#[test]
fn every_subtype_the_vocabulary_declares_is_a_body_the_vectors_carry() {
    let suite = suite_named("trace-marker.json");
    let written: BTreeSet<String> = suite
        .cases
        .iter()
        .filter(|c| c.mutation.is_none())
        .map(|c| {
            c.input.json["subtype"]
                .as_str()
                .expect("an exemplar carries a subtype")
                .to_string()
        })
        .collect();
    let declared: BTreeSet<String> = MarkDetail::SUBTYPES.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        written, declared,
        "the subtypes the vectors carry and the subtypes the vocabulary declares are not the \
         same set",
    );
}

/// Activity states use kebab-case while trace subtypes use snake_case.
/// Check actual bytes to prevent a state word entering the wrong namespace.
#[test]
fn the_state_words_are_kebab_case_and_the_trace_subtypes_are_snake_case() {
    let states = [
        ResidentState::Starting,
        ResidentState::Running,
        ResidentState::HandingOff,
        ResidentState::HandedOff,
        ResidentState::Stopped,
        ResidentState::Unreachable,
    ];
    let hyphenated: Vec<&str> = states
        .iter()
        .map(ResidentState::as_wire)
        .filter(|w| w.contains('-'))
        .collect();
    assert_eq!(
        hyphenated,
        vec!["handing-off", "handed-off"],
        "the state words this test is about are no longer the hyphenated ones",
    );
    for word in &hyphenated {
        assert!(
            !MarkDetail::SUBTYPES.contains(word),
            "{word} is a state word and a trace subtype at once",
        );
    }
    assert!(MarkDetail::SUBTYPES.contains(&"handed_off"));
    assert_eq!(
        case_of(
            "trace-marker.json",
            "marker.structural.a_kebab_case_state_word_as_a_subtype"
        )
        .verdict["rust"]
            .outcome,
        "reject",
    );
}

/// Numeric subtypes deserialize by variant position in Rust, as the
/// generated mutation revealed. The writer emits strings and the phone
/// rejects numbers as structured markers, but reordering variants still
/// changes Rust's interpretation of stored numeric inputs such as subtype 4.
#[test]
fn a_numeric_subtype_selects_a_variant_by_its_position() {
    let case = case_of(
        "trace-marker.json",
        "marker.structural.a_subtype_given_as_a_variant_ordinal",
    );
    assert_eq!(case.verdict["rust"].outcome, "accept");
    let parsed: MarkerBody =
        serde_json::from_value(case.input.json.clone()).expect("the case says this parses");
    assert_eq!(
        parsed.detail.as_subtype(),
        MarkDetail::SUBTYPES[4],
        "a numeric subtype no longer reads as the variant at that position",
    );
}

/// Check every command and reason word in trace exemplars as well as
/// in the source lists. Cycling unequal lists and deduplicating inputs
/// could otherwise omit a word from the files the phone reads. Mutant-only
/// coverage would not demonstrate a shape the writer actually emits.
#[test]
fn the_refused_marks_name_every_word_of_both_vocabularies() {
    let suite = suite_named("trace-marker.json");
    let words = |field: &str| -> BTreeSet<String> {
        suite
            .cases
            .iter()
            .filter(|c| c.shape == "marker" && c.mutation.is_none())
            .filter_map(|c| c.input.json.get(field)?.as_str().map(String::from))
            .collect()
    };
    assert_eq!(
        words("command"),
        RefusedCommand::ALL
            .iter()
            .map(|c| c.as_wire().to_string())
            .collect::<BTreeSet<String>>(),
    );
    assert_eq!(
        words("because"),
        RefusalReason::ALL
            .iter()
            .map(|r| r.as_wire().to_string())
            .collect::<BTreeSet<String>>(),
    );
}

/// Refusal fields are flat beside `subtype: refused` on the wire and
/// nested under `refused` in the registry. Keep those two representations
/// distinct so a local persistence shape cannot replace a trace body.
#[test]
fn a_refusal_is_flat_on_the_wire_and_nested_in_the_registry_file() {
    let mark = MarkKind::Refused {
        command: RefusedCommand::ApprovalResponse,
        because: RefusalReason::UnknownField,
    };
    assert_eq!(
        serde_json::to_value(mark).expect("a mark serializes"),
        json!({ "refused": { "command": "approval_response", "because": "unknown_field" } }),
        "the registry file's shape has moved",
    );
    let wire = case_of("trace-marker.json", "marker.refused")
        .input
        .json
        .clone();
    assert_eq!(wire["subtype"], json!("refused"));
    assert_eq!(wire["command"], json!("approval_response"));
    assert_eq!(wire["because"], json!("unknown_field"));
    assert_eq!(
        wire.get("refused"),
        None,
        "the wire carried the nested shape"
    );
    assert_eq!(
        case_of(
            "trace-marker.json",
            "marker.structural.the_registry_files_nested_refusal"
        )
        .verdict["rust"]
            .outcome,
        "reject",
    );
}

/// Expiry and decline remain distinct in both decision words and model
/// messages. Mislabeling expiry as decline can cause unwanted retries.
/// Mislabeling decline as expiry can make the model wait after an answer.
#[test]
fn an_expiry_is_not_a_decline_in_the_word_or_in_what_the_model_is_told() {
    let declined = case_of("approval.json", "decision.declined");
    let expired = case_of("approval.json", "decision.expired");
    assert_ne!(
        declined.input.json["decision"], expired.input.json["decision"],
        "an expiry and a decline arrive under one word",
    );

    let input = json!({ "command": "echo hi" });
    let deny = |decision: &Decision| {
        let out = control_response("req-1", decision, &input);
        assert_eq!(
            out["response"]["response"]["behavior"], "deny",
            "the tool ran on an answer that was not an allow",
        );
        out["response"]["response"]["message"]
            .as_str()
            .expect("a deny carries a message")
            .to_string()
    };
    let declined_message = deny(&Decision::Declined);
    let expired_message = deny(&Decision::Expired);
    assert_ne!(
        declined_message, expired_message,
        "the model is told the same thing about an expiry and a decline",
    );
    assert_eq!(declined_message, DECLINED_MESSAGE);
    assert_eq!(expired_message, EXPIRED_MESSAGE);
    assert!(
        expired_message.contains("has not declined") && expired_message.contains("Do not retry"),
        "the expiry message no longer tells the model it was not declined: {expired_message}",
    );
}

/// The typed imported boundary variants separate successful reads from
/// failures. A keyboard resume cannot emit a failure reason, and an unreadable
/// transcript cannot emit a parsed-line count. Measure reader tolerance of
/// those invalid combinations separately from writer expressibility.
#[test]
fn neither_boundary_can_carry_the_other_ones_field() {
    for id in [
        "imported_boundary.keyboard_resume",
        "imported_boundary.keyboard_resume_partly_read",
    ] {
        assert_eq!(
            case_of("imported.json", id).input.json.get("reason"),
            None,
            "{id} carried a failure's account",
        );
    }
    for id in [
        "imported_boundary.unreadable_too_large",
        "imported_boundary.unreadable_other",
        "imported_boundary.unreadable_from_an_older_control_plane",
    ] {
        assert_eq!(
            case_of("imported.json", id).input.json.get("unreadable_lines"),
            None,
            "{id}: a transcript that could not be read reported how many of its lines would not parse",
        );
    }

    // A resume's surplus reason parses but is omitted on serialization.
    // The unreadable case lacks its required reason and is rejected even
    // though it supplies a line count.
    let claiming_a_reason = case_of(
        "imported.json",
        "imported_boundary.structural.a_keyboard_resume_claiming_a_failures_reason",
    );
    assert_eq!(claiming_a_reason.verdict["rust"].outcome, "accept");
    let parsed: ImportedBoundary = serde_json::from_value(claiming_a_reason.input.json.clone())
        .expect("the case says this parses");
    assert_eq!(
        serde_json::to_value(&parsed).expect("a boundary serializes"),
        case_of("imported.json", "imported_boundary.keyboard_resume")
            .input
            .json,
        "a reason survived a boundary that has no field for one",
    );
    assert_eq!(
        case_of("imported.json", "imported_boundary.structural.a_later_word").verdict["rust"]
            .outcome,
        "reject",
    );
    assert_eq!(
        case_of(
            "imported.json",
            "imported_boundary.structural.an_unreadable_reporting_lines_it_never_read"
        )
        .verdict["rust"]
            .outcome,
        "reject",
    );
}

/// The test verifies serialization omission rules for optional import markers.
/// The app checks their values, while Rust may reject null or normalize null,
/// false and zero to absent fields. It verifies both mutated verdicts and the
/// serialized result after parsing.
#[test]
fn a_key_this_writer_omits_is_a_different_record_when_it_is_written() {
    let plain = case_of("imported.json", "imported_record.said")
        .input
        .json
        .clone();
    assert_eq!(plain.get("tunel_origin"), None);
    assert_eq!(plain.get("unanswered"), None);

    let with_null = with(&plain, "/at", json!(WHEN)); // Keep a valid base for the null-origin case.
    let mut nulled = with_null.as_object().expect("an object").clone();
    nulled.insert("tunel_origin".into(), Value::Null);
    let nulled = Value::Object(nulled);
    assert_ne!(nulled, plain);
    let parsed: ImportedRecord =
        serde_json::from_value(nulled).expect("an absent marker written as null still parses");
    assert_eq!(
        serde_json::to_value(&parsed).expect("a record serializes"),
        plain,
        "a marker written as null came back as one the phone would read",
    );

    // A null `unanswered` is not a boolean and fails Rust deserialization.
    assert_eq!(
        case_of("imported.json", "imported_record.dangling.null.unanswered").verdict["rust"]
            .outcome,
        "reject",
    );
    let mut explicit = plain.as_object().expect("an object").clone();
    explicit.insert("unanswered".into(), json!(false));
    let parsed: ImportedRecord =
        serde_json::from_value(Value::Object(explicit)).expect("an explicit false still parses");
    assert_eq!(
        serde_json::to_value(&parsed).expect("a record serializes"),
        plain,
    );

    let whole = case_of("imported.json", "imported_boundary.keyboard_resume")
        .input
        .json
        .clone();
    assert_eq!(whole.get("unreadable_lines"), None);
    let mut zeroed = whole.as_object().expect("an object").clone();
    zeroed.insert("unreadable_lines".into(), json!(0));
    let parsed: ImportedBoundary =
        serde_json::from_value(Value::Object(zeroed)).expect("an explicit zero still parses");
    assert_eq!(
        serde_json::to_value(&parsed).expect("a boundary serializes"),
        whole,
    );
}

/// Witnessed Tunel and imported records require distinct `type` values so
/// readers can identify transcript backfill explicitly.
#[test]
fn the_kind_is_what_tells_a_witnessed_record_from_an_imported_one() {
    for case in suite_named("imported.json")
        .cases
        .iter()
        .filter(|c| c.mutation.is_none())
    {
        assert_eq!(
            case.input.json["type"],
            json!("imported"),
            "{} does not say where it came from",
            case.id,
        );
    }
    for case in suite_named("trace-marker.json")
        .cases
        .iter()
        .filter(|c| c.mutation.is_none())
    {
        assert_eq!(case.input.json["type"], json!("tunel"), "{}", case.id);
    }
    assert_eq!(
        serde_json::to_value(RecordKind::Tunel).expect("a kind serializes"),
        json!("tunel"),
    );
    assert_eq!(
        serde_json::to_value(ImportedKind::Imported).expect("a kind serializes"),
        json!("imported"),
    );
    assert_eq!(
        case_of(
            "imported.json",
            "imported_record.structural.a_witnessed_kind"
        )
        .verdict["rust"]
            .outcome,
        "reject",
    );
    assert_eq!(
        case_of(
            "trace-marker.json",
            "marker.structural.a_harness_records_kind"
        )
        .verdict["rust"]
            .outcome,
        "reject",
    );
}

/// The approval card presents the information used to grant authority.
/// An unsupported discriminator falls back to a raw record without approval
/// controls. Require the declared permission, plan and question variants.
#[test]
fn a_card_arrives_under_one_of_three_words_and_no_other() {
    let suite = suite_named("approval-card.json");
    let words: BTreeSet<String> = suite
        .cases
        .iter()
        .filter(|c| c.shape == "approval_card" && c.mutation.is_none())
        .map(|c| {
            c.input.json["card"]
                .as_str()
                .expect("a card carries its word")
                .to_string()
        })
        .collect();
    assert_eq!(
        words,
        ["permission", "plan", "question"]
            .into_iter()
            .map(String::from)
            .collect::<BTreeSet<String>>(),
    );
    assert_eq!(
        case_of(
            "approval-card.json",
            "approval_card.structural.a_fourth_card_word"
        )
        .verdict["rust"]
            .outcome,
        "reject",
    );
}

fn suite_named(file: &str) -> Suite {
    suites()
        .into_iter()
        .find(|(name, _)| *name == file)
        .unwrap_or_else(|| panic!("no suite {file}"))
        .1
}

fn case_of(file: &str, id: &str) -> Case {
    suite_named(file)
        .cases
        .into_iter()
        .find(|c| c.id == id)
        .unwrap_or_else(|| panic!("no case {id} in {file}"))
}
