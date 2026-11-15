//! Conformance vectors for the activity-map lifecycle words and the **trace body vocabulary** — the words this
//! control plane puts into a resident's trace and the phone reads back out of
//! it.
//!
//! The format is documented once, in `crates/proto/tests/vectors/README.md`,
//! and that document is the contract. This file is the second generator
//! written against it, so it writes its own directory —
//! `crates/proto/tests/vectors/tunel-cp/` — and owns it completely: it writes
//! every `*.json` in it and fails on one it did not write. No vector data is
//! shared with the generator in `crates/proto`: no index, no manifest, no
//! ordering. The eight JSON mutation primitives come from
//! `proto::testing::vectors`.
//!
//! ## Why a second generator rather than moving the types
//!
//! `crates/proto/tests/vectors.rs` covers the shapes `proto` owns. These are
//! not among them: `MarkKind`/`MarkDetail`/`MarkerBody` live in
//! `crates/tunel-cp/src/lifecycle.rs`, the imported boundaries in
//! `daemon/transcript.rs`, the approval card in `approval.rs`. `tunel-cp`
//! depends on `proto` and not the reverse, so a generator in `proto` cannot
//! see any of them, and moving them across would widen a crate boundary that
//! is inside an open security audit for nothing the gate needs.
//!
//! ## What is generated, and what is declared
//!
//! An exemplar is built by constructing the Rust value and serializing it, so
//! it is the bytes this server writes rather than a fixture somebody typed.
//! Every must-reject case is then derived from an exemplar mechanically — drop
//! a field, retype it, null it, empty it, add a field nobody asked for — at
//! every path in it, and **the verdict is measured by running the type's own
//! reader**, never asserted by hand.
//!
//! Only the *structural* faults are declared: bytes that are not an object, a
//! subtype from the wrong namespace, the registry file's shape put on the
//! wire. Each of those is about no field, so nothing can derive them.
//!
//! ## No `fault`, and which sides
//!
//! **No refusal vocabulary.** Nothing in this system refuses a trace body at
//! runtime and tells the operator why: these bodies are written here and read
//! on the phone, and a Rust refusal is the type declining to describe the
//! bytes rather than a word anybody reads. The format says a side without such
//! a vocabulary omits `fault`, and these suites do.
//!
//! **`sides` is per suite, and it is what decides where a shape is written.**
//! None of these shapes is identified by a frame kind — they all ride a
//! `trace` frame and are told apart by `body.type` and `body.subtype`
//! underneath it — so `kinds` is empty throughout and the TypeScript reader
//! routes them by shape name instead, through the app's own `toTraceItems`.
//! On that side "accept" means the app drew the record as the shape it claims
//! and "reject" means it fell to the raw line, which is the only refusal a
//! trace body has: `toTraceItems` cannot fail, deliberately, because a record
//! nothing understands must still be readable.
//!
//! Two shapes are `["rust"]` all the same, and the reason is worth reading
//! before moving one. `decision` is this control plane's own answer vocabulary
//! and never reaches a phone at all — the word a device sends is the *action*
//! (`decline`), which is a case in that suite rather than its subject.
//! `approval_request` is the request as the **pending store** holds it, which
//! carries `tool_use_id` and the whole tool `input` and carries no `type` or
//! `subtype`; what a phone receives is `request_record`'s projection of it.
//! Declaring `ts` on those bytes would measure the phone's card reader against
//! a body it never sees. They therefore live in their own suite, since `sides`
//! is a property of a file: a suite declaring a side is claiming a reader for
//! **every** shape in it.
//!
//! ## What these vectors are for
//!
//! Four properties, each of which has a way of being got wrong that costs a
//! record nobody can read:
//!
//! - **An expiry is not a decline.** Different words, different message. A
//!   model that reads one for the other retries what it was told not to do.
//! - **`keyboard_resume` cannot carry a failure's reason, and `unreadable`
//!   cannot report lines it did not fail to parse.** The `subtype`-tagged enum
//!   is what makes both inexpressible.
//! - **Omitted keys stay omitted.** `unanswered`, `tunel_origin` and
//!   `unreadable_lines` are read on the phone by *presence*, so a body writing
//!   one as `null` is a different record.
//! - **Two vocabularies on one wire.** `ResidentState`'s words are kebab-case
//!   and ride the activity map; the `{"type":"tunel","subtype":…}` namespace is
//!   snake_case and rides the trace. Reversing them puts a word in a durable
//!   trace that no reader is looking for.
//!
//! ## Regenerating
//!
//! ```text
//! TUNEL_UPDATE_VECTORS=1 cargo test -p tunel-cp --test vectors
//! ```
//!
//! Then read the diff. A change to it is a change to the protocol, and the
//! point of checking the files in is that the diff is what review sees.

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
    Boundary, ImportedBoundary, ImportedKind, ImportedRecord, Origin, Role, Source,
};

/// The format version, shared with every other generator. Bumped when a reader
/// would have to change; see `crates/proto/tests/vectors/README.md`.
const FORMAT: &str = "tunel-vectors/1";

/// Which generator wrote the files, recorded in each one so that a reader
/// holding a file knows where its shape is decided.
const GENERATOR: &str = "crates/tunel-cp/tests/vectors.rs";

/// The two side words. `BOTH` is what a suite declares when the phone reads
/// the shape as well, which is most of this vocabulary.
const RUST: &str = "rust";
const TS: &str = "ts";
const BOTH: [&str; 2] = [RUST, TS];

/// The directory this generator owns, under `crates/proto/tests/vectors/`.
/// Named after this crate: one directory per generator, so neither has to know
/// the other's file list.
const OWNED_DIR: &str = "tunel-cp";

/// The field an unknown-field case adds. The same spelling the other generator
/// uses, so a reader recognises the case without parsing its id.
const SURPLUS_FIELD: &str = "a_field_from_a_later_server";

/// One instant, used everywhere a body carries a time, so that a diff of these
/// files is never a diff of the clock.
const WHEN: u64 = 1_786_713_766_236;

// ---------------------------------------------------------------- the format

#[derive(Serialize)]
struct Suite {
    format: &'static str,
    suite: &'static str,
    generator: &'static str,
    surface: &'static str,
    /// Always `json` here: none of these bodies is a signature's subject, so
    /// nothing about them survives in bytes and not in a value.
    subject: &'static str,
    signed: bool,
    /// The strictness table, per surface rather than per protocol.
    unknown_fields: &'static str,
    /// The languages that assert this suite.
    sides: Vec<&'static str>,
    /// Where the sides deliberately disagree, with the reason. Empty while
    /// only one side asserts: a suite no second side reads cannot claim a
    /// disagreement.
    asymmetries: Vec<Value>,
    shapes: BTreeMap<&'static str, ShapeInfo>,
    cases: Vec<Case>,
}

#[derive(Serialize)]
struct ShapeInfo {
    /// The frame kinds that carry this shape — empty throughout, because these
    /// shapes are not identified by a frame kind. Every one of them rides a
    /// `trace` frame and is dispatched on `type` and `subtype` inside the body.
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
    /// Absent throughout, and deliberately: see this file's header. The format
    /// says a side with no closed refusal vocabulary omits it, and a reader
    /// that does not have the concept ignores it.
    #[serde(skip_serializing_if = "Option::is_none")]
    fault: Option<&'static str>,
}

impl Input {
    fn new(json: Value) -> Self {
        Self { json }
    }

    /// The artefact as one string, for deduplication only.
    fn key(&self) -> String {
        self.json.to_string()
    }
}

/// The two outcome words. Written here rather than spelled at each use, so
/// that a verdict computed for one side and a verdict declared for the other
/// cannot differ by a typo.
const ACCEPT: &str = "accept";
const REJECT: &str = "reject";

// ----------------------------------------------------- the shapes and probes

/// A real reader, as the derivation reaches it: whether this type describes
/// these bytes.
type Probe = Box<dyn Fn(&Value) -> bool>;

/// The probe for a shape is the type's own `Deserialize`.
///
/// For `ApprovalRequest` that is a reader production runs: a held request is
/// written to the pending store and read back by whatever control plane starts
/// next, so a name that only serializes is a card that comes back from a
/// restart unanswerable. For the rest it is the declaration of the shape
/// rather than a parser anything runs — these bodies are written here and read
/// on the phone — and the unit tests beside each type already treat it that
/// way.
fn reads<T: DeserializeOwned>() -> Probe {
    Box::new(|value: &Value| serde_json::from_value::<T>(value.clone()).is_ok())
}

struct ShapeSpec {
    name: &'static str,
    note: &'static str,
    /// Named exemplars, each the serialization of a constructed Rust value.
    exemplars: Vec<(&'static str, Value)>,
    probe: Probe,
    /// Faults that are about no field of any exemplar.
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

/// The body a mark of this kind becomes, built the way the daemon builds one.
fn marker(kind: MarkKind, reason: Option<&str>) -> Value {
    MarkerBody::of(kind, WHEN, reason.map(str::to_string)).to_body()
}

/// The lifecycle's own account of a refused connection, taken from the table
/// that decides it rather than retyped here — it is the only mark that carries
/// a sentence, and the sentence is the daemon's.
fn the_one_mark_with_an_account() -> (MarkKind, Option<&'static str>) {
    let mark = lifecycle::mark(
        ResidentState::Starting,
        &Event::ConnectionRefused,
        ResidentState::Stopped,
    )
    .expect("a refused connection owes a mark");
    (mark.kind, mark.reason)
}

/// One mark per refusal word and one per refused command, named after the pair
/// it carries.
///
/// The twin of `refusal_pairs` in `crates/proto/tests/vectors.rs`, and
/// deliberately a copy rather than an import: a generator cannot use another
/// generator's test binary, and this file already carries its own `walk`,
/// `push` and `escape` for the same reason. The argument for zipping the two
/// lists rather than crossing them is written out there.
///
/// Why it is needed *here* as well as there: the same two words ride two
/// surfaces. On `control` they are a `refused` frame body, which the phone
/// reads with `parseRefused` and draws through `model/refusals.ts`; inside a
/// session's trace they are this mark, which the phone draws through
/// `trace.ts`. Two tables, two readers, and an exemplar on one surface holds
/// neither of the other's.
fn refusal_pairs() -> Vec<(&'static str, RefusedCommand, RefusalReason)> {
    let commands = RefusedCommand::ALL;
    let reasons = RefusalReason::ALL;
    (0..commands.len().max(reasons.len()))
        .map(|i| {
            let command = commands[i % commands.len()];
            let because = reasons[i % reasons.len()];
            // See the twin: an exemplar name is `&'static str` throughout, and
            // one built from two wire words has to be made to live that long.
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
            // The two words ride flat beside `subtype`. Nested
            // (`{"refused":{…}}`) is the registry file's shape, which no client
            // has ever seen, and one of this suite's structural cases is that
            // shape put on the wire.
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
            // The only mark that carries an account, and the account is the
            // table's own sentence: no state word says why a launch that never
            // connected was disbelieved rather than merely lost.
            ("stopped_with_an_account", marker(accounted, account)),
        ]
        .into_iter()
        .chain(refusals)
        .collect(),
        probe: reads::<MarkerBody>(),
        structural: vec![
            (
                // The registry file's shape on the wire. Externally tagged,
                // because that file is a Rust structure two processes read
                // back; the phone has never seen it and does not read it.
                "the_registry_files_nested_refusal",
                json!({
                    "type": "tunel",
                    "refused": { "command": "approval_response", "because": "unknown_field" },
                    "state_since": WHEN,
                }),
            ),
            (
                // `ResidentState::as_wire`'s spelling of the same concept. It
                // rides the activity map, not the trace, and the two have been
                // confused before.
                "a_kebab_case_state_word_as_a_subtype",
                json!({ "type": "tunel", "subtype": "handed-off", "state_since": WHEN }),
            ),
            (
                // The imported vocabulary's word in the `tunel` namespace.
                "a_subtype_from_the_imported_vocabulary",
                json!({ "type": "tunel", "subtype": "keyboard_resume", "state_since": WHEN }),
            ),
            (
                // `type` is the field a reader dispatches on, and it decides
                // whether the record is this control plane's or the harness's.
                "a_harness_records_kind",
                json!({ "type": "assistant", "subtype": "stopped", "state_since": WHEN }),
            ),
            (
                // Measured, and not what anyone would have written down: a
                // `subtype` that is a *number* selects a variant by its
                // position in the declaration, so `4` reads back as the fifth
                // word. Nothing writes one and no reader on the phone would
                // draw one, but the vectors say what these bytes do rather than
                // what they ought to — and this is the case that says a
                // reordering of the variants is a change to what a numeric
                // subtype means.
                "a_subtype_given_as_a_variant_ordinal",
                json!({ "type": "tunel", "subtype": 4, "state_since": WHEN }),
            ),
            (
                // A word off `Object.prototype`. Nothing mints one and no type
                // here can express one, and it is a case because the *lookup*
                // on the other side is a table indexed by a word that arrived
                // over the wire: a phone that read this one as a member would
                // draw a function where a mark belongs. Stated as bytes so that
                // the rule is part of what the two languages agree on rather
                // than a convention one of them remembers.
                "a_subtype_from_the_prototype_chain",
                json!({ "type": "tunel", "subtype": "toString", "state_since": WHEN }),
            ),
            (
                // The same for the field that decides which reader runs at all.
                "a_record_type_from_the_prototype_chain",
                json!({ "type": "toString", "subtype": "stopped", "state_since": WHEN }),
            ),
            (
                // The two refusal words on a subtype that is not `refused`.
                // The type cannot express it, so no site can write one; a
                // reader tolerates the surplus and drops it, and this case is
                // what states which of those two is true.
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

/// One imported conversational record, as the pick-up path writes it.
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
        // Written only where a person typed it, which is the same marker
        // `deliver_chat` puts on the operator's own words.
        tunel_origin: typed.then_some(Origin::Operator),
        unanswered,
    })
    .expect("an imported record is plain JSON data")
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
                // The plain case: five keys and no more.
                ("said", imported(Role::Assistant, false, false)),
                // What a person typed, which is the only thing that carries
                // the origin marker.
                ("typed", imported(Role::User, true, false)),
                // A turn the session was stopped before it could answer. The
                // reply was never persisted anywhere, so this is not a reply
                // that failed to arrive.
                ("dangling", imported(Role::User, true, true)),
            ],
            probe: reads::<ImportedRecord>(),
            structural: vec![
                (
                    // The distinction the kind exists for: an agent reading a
                    // trace tells witnessed from imported by reading a field,
                    // and a single-variant type is what makes the wrong answer
                    // unbuildable rather than merely unwritten.
                    "a_witnessed_kind",
                    json!({
                        "type": "tunel", "source": "terminal", "role": "user",
                        "at": WHEN, "message": {},
                    }),
                ),
                (
                    // "Imported" says only that the tunnel did not see it
                    // happen; the source is a closed set all the same.
                    "a_source_nothing_declares",
                    json!({
                        "type": "imported", "source": "phone", "role": "user",
                        "at": WHEN, "message": {},
                    }),
                ),
            ],
        },
        ShapeSpec {
            name: "imported_boundary",
            note: "the edge of a held period: the sentence that explains everything under it, or \
                   the note that stands where the words would have been — and neither can carry \
                   the other's field",
            exemplars: vec![
                (
                    // A transcript read whole. `unreadable_lines` is omitted,
                    // not written as 0: a zero reads as a claim rather than as
                    // silence.
                    "keyboard_resume",
                    boundary(Boundary::KeyboardResume {
                        unreadable_lines: 0,
                    }),
                ),
                (
                    // A transcript read in part, which is a weaker claim and
                    // says so.
                    "keyboard_resume_partly_read",
                    boundary(Boundary::KeyboardResume {
                        unreadable_lines: 3,
                    }),
                ),
                (
                    // The honest failure: a hole the operator can see beats a
                    // conversation that silently resumes.
                    "unreadable",
                    boundary(Boundary::Unreadable {
                        reason: "the transcript could not be found".into(),
                    }),
                ),
            ],
            probe: reads::<ImportedBoundary>(),
            structural: vec![
                (
                    // A boundary claiming the transcript was and was not read.
                    // No site can write one — the type has no field for it —
                    // and this case is what states what a reader does with the
                    // bytes anyway.
                    "a_keyboard_resume_claiming_a_failures_reason",
                    json!({
                        "type": "imported", "source": "terminal",
                        "subtype": "keyboard_resume", "at": WHEN,
                        "reason": "the transcript could not be found",
                    }),
                ),
                (
                    // The same thing from the other side: a transcript that
                    // could not be opened, reporting how many of its lines
                    // would not parse.
                    "an_unreadable_reporting_lines_it_never_read",
                    json!({
                        "type": "imported", "source": "terminal",
                        "subtype": "unreadable", "at": WHEN, "unreadable_lines": 3,
                    }),
                ),
                (
                    // A word off `Object.prototype`, for the same reason it is
                    // a case on a mark: the boundary vocabulary is a table
                    // indexed by a word off the wire, and a reader that walked
                    // out of it would draw a function where a hole in the
                    // conversation belongs.
                    "a_subtype_from_the_prototype_chain",
                    json!({
                        "type": "imported", "source": "terminal",
                        "subtype": "toString", "at": WHEN,
                    }),
                ),
                (
                    // The lifecycle vocabulary's word in the imported
                    // namespace. Deliberately two lists: neither of these
                    // boundaries is a transition the control plane performed.
                    "a_subtype_from_the_lifecycle_vocabulary",
                    json!({
                        "type": "imported", "source": "terminal",
                        "subtype": "picked_up", "at": WHEN,
                    }),
                ),
                // A boundary with no `subtype` at all is not declared here: it
                // is exactly `keyboard_resume` with its tag removed, so the
                // derivation already produces those bytes and states the same
                // thing under `keyboard_resume.remove.subtype`.
            ],
        },
    ]
}

/// The card every shape here is built around, in one place: the request shape
/// carries a copy, and two spellings of it would let the two suites disagree
/// about what a card is.
fn permission_card() -> ApprovalCard {
    ApprovalCard::Permission {
        input: json!({ "command": "echo hi", "description": "Say hi" }),
    }
}

/// The card alone — the one shape here a phone really receives, and the reason
/// it is a suite of its own.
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
                        // The card's own flag, not the model's: both harnesses expect the
                        // client to offer the free-text answer. False here keeps these
                        // exemplars' bytes exactly as they were.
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
        ],
        probe: reads::<ApprovalCard>(),
        structural: vec![
            ("a_fourth_card_word", json!({ "card": "diff", "input": {} })),
            ("no_card_word", json!({ "input": {} })),
        ],
    }]
}

/// The two shapes that stay behind the wire: what a control plane holds while
/// a card waits, and the answer it is given. Neither reaches a phone in these
/// bytes — see this file's header.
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
                    // Carried out and back untouched: the harness honours an
                    // offer only when it matches what it itself proposed, so
                    // anything that reshaped it here would be a rule the
                    // operator was told was written and was not.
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
                // Not a decline, and the whole reason it is its own word: a
                // model told it was declined would reasonably try something
                // else, and this one is told to stop and wait.
                ("expired", decision(&Decision::Expired)),
            ],
            probe: reads::<Decision>(),
            structural: vec![
                (
                    // The word a device sends on the wire is the *action*
                    // (`decline`); this enum's word is the state it produces
                    // (`declined`). The handler maps one to the other, and a
                    // record filed under the action word is not one this reads.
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

// ------------------------------------------------------------ the derivation

/// Keeps a case unless an earlier one of the same shape already produced the
/// same artefact. Two exemplars that differ in one field derive the same mutant
/// of another — a partly-read boundary with its line count removed *is* the
/// whole-read one — and one case per artefact is what the file states.
fn push(case: Case, seen: &mut BTreeSet<String>, cases: &mut Vec<Case>) {
    if seen.insert(case.input.key()) {
        cases.push(case);
    }
}

struct SuiteSpec {
    suite: &'static str,
    surface: &'static str,
    /// The languages that have a reader for every shape in this suite. A side
    /// is claimed per file, so a shape the other language does not read at all
    /// belongs in a suite of its own rather than in this one with an excuse
    /// beside it.
    sides: Vec<&'static str>,
    shapes: Vec<ShapeSpec>,
}

// ------------------------------------------------- where the two sides differ

/// One place the phone's reader and this one deliberately disagree.
///
/// **This is a claim about the other language, not a measurement of it.** This
/// process cannot run `trace.ts`, so the `ts` verdict on every case here is
/// derived from this table — and `pwa/test/vectors.test.ts` runs the app's real
/// readers over the same files and fails on any row that is wrong, missing or
/// stale. A row nobody exhibits is a stale declaration and turns that gate red
/// too. So the table is written here, argued here, and checked there.
///
/// One row per (shape, path), because the format's `asymmetries` are keyed that
/// way and two rows would write the same entry twice; `ops` narrows a row to
/// the mutations it is actually about, which matters where a field diverges on
/// one mutation and agrees on the others.
struct Divergence {
    shape: &'static str,
    /// The pointer this is about, or `None` for a fault about no field — which
    /// `what` then names. A `None` row is written to the file as `*`, the
    /// format's word for the whole shape.
    path: Option<&'static str>,
    /// The mutations this row covers; empty means every mutation at that path.
    /// A field the phone reads through a table that falls back diverges on
    /// `empty` and agrees on `remove`, and a row that claimed both would be
    /// declaring a leniency the phone does not have.
    ops: &'static [&'static str],
    /// The structural fault this row covers, where `path` is `None`.
    what: Option<&'static str>,
    /// What the phone does with these bytes: `accept` where it draws the record
    /// as the shape it claims, `reject` where it falls the record to the raw
    /// line.
    ts: &'static str,
    why: &'static str,
}

impl Divergence {
    fn covers(&self, mutation: Option<&Mutation>) -> bool {
        let Some(mutation) = mutation else {
            // An exemplar. Nothing diverges on a body this server really
            // writes: if it did, the phone could not draw a record this
            // control plane mints every day.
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

/// Every place the two readers of this vocabulary differ, and why.
///
/// Each was found by generating these vectors and running the app's readers
/// over them, never by reasoning from the code. Read them as one statement and
/// the shape of the disagreement is visible: **this control plane is the writer
/// and the phone is the reader**, so a field this side requires is often one
/// the phone does not read at all — and losing it costs a clock reading or an
/// explanation, never the record. The one place that reverses is `message`,
/// which rides here as an opaque value and is parsed only there.
const DIVERGES: &[Divergence] = &[
    // ---- the control plane's own marks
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
              so a word this build has never heard of — an empty one included — reads as \"a \
              command this build does not know\". That is what lets a phone draw a refusal a later \
              server invents a word for, and it is why the sender's own text never reaches a \
              screen. A word that is not a string at all is a different matter and refused by \
              both",
    },
    Divergence {
        shape: "marker",
        path: Some("/because"),
        ops: &["empty"],
        what: None,
        ts: ACCEPT,
        why: "the same rule for the second word: the sentence under REFUSED is composed from this \
              app's own tables, never from the record's text",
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
    // ---- what a keyboard said while the tunnel was not watching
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
    // The message subtree, where the strictness reverses. Declared per path
    // rather than as one whole-shape row, because the record's own fields
    // diverge the other way and a `*` row would take their check down with them.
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
        // Every mutation of the block but the surplus field, which is the one
        // an object gets and the one both sides tolerate: leniency about fields
        // nobody asked for is what lets this protocol grow without a version
        // bump, and it holds inside a message as much as around it.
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
    // ---- the edge of a held period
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
        what: Some("an_unreadable_reporting_lines_it_never_read"),
        ts: ACCEPT,
        why: "a boundary claiming to have counted the lines of a transcript it could not open. \
              The type has no field for it, so no site can write one; this side refuses the bytes \
              and the phone draws the boundary — and, because it reads the count wherever it \
              finds one, draws \"3 lines could not be read\" under a period nothing was read of \
              at all. Worth knowing before those bytes are made writable",
    },
];

/// The row that decides a case's `ts` verdict, or `None` where the two sides
/// agree — which is the overwhelming majority, and the reason the file is worth
/// having.
fn divergence(shape: &str, mutation: Option<&Mutation>) -> Option<&'static Divergence> {
    DIVERGES
        .iter()
        .find(|d| d.shape == shape && d.covers(mutation))
}

/// The `asymmetries` table a suite declares: one entry per row of `DIVERGES`
/// whose shape this suite carries, in the format's own vocabulary. Empty where
/// no second side asserts — a suite one language reads cannot claim a
/// disagreement with anybody.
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

        // Every exemplar first, then every mutant. A shape carries exemplars
        // that are each other with one field removed — a boundary read whole
        // against one read in part, a record nobody answered against one
        // nobody typed — so a mutant can land on an exemplar's artefact, and
        // it is dropped in favour of the exemplar rather than the other way
        // round. A body this server writes every day must not be filed as a
        // fault.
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
                // Emptiness is a value rather than a type, and the two are
                // different faults: a word that exists to be matched against a
                // table matches nothing when it is empty.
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

        // Every shape is asked what it does with bytes that are not an object
        // at all, derived rather than listed: the one fault every parser has to
        // answer and the one nobody writes down.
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
        // Leniency is what lets the protocol grow additively without a version
        // bump, and a bump is a phone that shows nothing until the operator
        // force-closes it. Nothing here is signed, so nothing here is closed.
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
            // The phone's verdict is declared rather than measured — nothing
            // here can run its readers — and the declaration is what the
            // TypeScript half of this gate holds the app to.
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

// --------------------------------------------------------------- the suites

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

// ------------------------------------------------------------------ the gate

fn vectors_dir() -> PathBuf {
    // The other generator's directory, reached from this crate's manifest.
    // Everything on the wire is one protocol and a reader that has to look in
    // two places will eventually look in one.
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

/// The drift gate.
///
/// A vector file that is never compared is a third hand-maintained copy of the
/// protocol, which is the thing this round exists to delete. This is what makes
/// the checked-in bytes an artefact of the types rather than a document beside
/// them.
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

    // A generator owns its directory completely. A suite that was renamed or
    // removed leaves a file behind, and a stale file is read by the other
    // language exactly as if it were current.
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

// ---------------------------------------- what the vectors have to say

/// A vector set with nothing to refuse proves nothing. Asserted per shape
/// rather than in total, because a total stays true while one shape empties.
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

/// Every row of `DIVERGES` reaches cases, in a suite that claims the other
/// side.
///
/// The row is a claim about TypeScript and only that language can say whether
/// it is true — but a row that lands on *nothing* is a different failure, and
/// one this side can see: a path that was renamed, or an `ops` list narrowed
/// past every case it had. It would leave the file with a declaration nobody
/// exhibits and every verdict computed as though the two sides agreed, which is
/// exactly the state the table exists to make impossible.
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

/// An id names one case.
///
/// A reader reports a failure by id and a review argues about one by id, so two
/// cases under one name is a conversation about the wrong bytes. Deduplication
/// is by artefact and cannot catch this: two different artefacts can be reached
/// by two paths that produce the same name.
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

/// Every body the writer really builds is a case in its own right.
///
/// This vocabulary is full of exemplars that are each other with one field
/// gone: a boundary read whole is the partly-read one with `unreadable_lines`
/// removed; a record nobody answered is the typed one with `unanswered`
/// removed; the plain `stopped` mark is the accounted one without its
/// sentence. Each of those derives a mutant that lands exactly on another
/// exemplar's artefact, and only one of the two is kept. If the mutant wins, a
/// body this server writes every day is filed in the vectors as a fault, and
/// every other assertion here stays green while it happens.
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

/// Every structural fault this generator declares is a case in its own right.
///
/// The same trap as the one above, from the other end. A structural fault is
/// declared *because* it is about no field of any exemplar — so if one collides
/// with a derived mutant it is dropped as a duplicate, and the name somebody
/// chose to argue about it under is gone while the file still looks complete.
/// Either the declaration was redundant and should go, or the fault is not
/// structural after all; both are worth being told.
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

/// The shapes a suite is built from, by file name — so a test can walk the
/// writer's own exemplars rather than the file's account of them.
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

/// One case per field, per mutation, at every path — the rule the format states
/// as what bounds how far equivalence between two languages reaches.
///
/// Asserted by walking the exemplars again and demanding the case exist, rather
/// than by counting: a count stays true when one field's cases are replaced by
/// another's.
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
                    // A derived case can collide with one an earlier exemplar
                    // of the same shape already produced, and is dropped as a
                    // duplicate rather than written twice; the artefact is
                    // still covered.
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

/// The strictness table, asserted through the cases rather than through the
/// header that claims it.
///
/// None of these surfaces is signed, so a field a later server adds must reach
/// an older reader without a version bump — and a bump is a phone that shows
/// nothing until it is force-closed.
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

/// Every subtype the vocabulary declares has an exemplar of its own, and the
/// vectors name no word the vocabulary does not.
///
/// Walked from `MarkDetail::SUBTYPES`, which is the list the type keeps rather
/// than one written out here: a ninth variant cannot be added without
/// `as_subtype` failing to compile, and this is what makes the ninth word
/// appear in the vectors too.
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

/// The two vocabularies on one wire, stated as bytes rather than as prose.
///
/// `ResidentState::as_wire` produces kebab-case words for the activity map; the
/// trace's subtypes are snake_case. Confusing them puts a word in a durable
/// trace that no reader is looking for, and it has been confused before.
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
    // And the reader refuses the kebab spelling outright, which is the case
    // the file carries.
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

/// A numeric `subtype` is read as a variant's position, not refused.
///
/// Found by generating these vectors rather than by reading the code: the
/// derivation retypes every string field and this one came back accepted. It is
/// harmless as things stand — nothing writes a number there and the phone
/// matches on words — but it is pinned because it makes the *order* of the
/// variants part of what the bytes mean, and nothing else in this system says
/// so. A reordering that a reader of `MarkDetail` would call a no-op changes
/// what `{"subtype": 4}` is.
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

/// Every word of both refusal vocabularies reaches the checked-in file, which
/// is the only thing the phone's half of this gate can read.
///
/// The twin of the same assertion in `crates/proto/tests/vectors.rs`, over the
/// other surface the two words ride. `refusal_pairs` zips two lists of
/// different lengths and the derivation deduplicates by artefact, so "the
/// lists are complete" and "the file names every word" are two claims and this
/// is the second. Exemplars only: a mutant carrying a word is bytes nothing
/// writes.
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

/// A refusal's two words ride flat beside `refused` on the wire, and nested
/// under it in the registry file — which no client has ever seen.
///
/// Both shapes exist and both are correct where they are; putting either in the
/// other's place is the thing the two types exist to make impossible.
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
    // And the nested shape, put on the wire, is not a record this reads.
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

/// An expiry is not a decline.
///
/// Two claims, and they fail separately. The words differ, so the trace and the
/// phone can tell them apart; and what the *model* is told differs, which is
/// the one that matters — a model that reads an expiry as a decline retries
/// what it was told not to do, and one that reads a decline as an expiry sits
/// waiting for a person who already answered.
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
    // The words the constant exists for: silence is not refusal, and the model
    // is told to stop rather than to try something else.
    assert!(
        expired_message.contains("has not declined") && expired_message.contains("Do not retry"),
        "the expiry message no longer tells the model it was not declined: {expired_message}",
    );
}

/// Neither boundary can carry the other's field.
///
/// A `keyboard_resume` with a `reason` would be a transcript that was and was
/// not read; an `unreadable` with a line count would claim to have read part of
/// a file it could not open. The `subtype`-tagged enum is what makes both
/// unwritable, and this says what a *reader* does with the bytes anyway — which
/// is the half prose kept getting wrong.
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
    assert_eq!(
        case_of("imported.json", "imported_boundary.unreadable")
            .input
            .json
            .get("unreadable_lines"),
        None,
        "a transcript that could not be read reported how many of its lines would not parse",
    );

    // A reader hands back neither. The reason on a resume is dropped rather
    // than refused — the record parses and re-emits without it — while the line
    // count on an unreadable takes the record's own required field's place and
    // is refused outright.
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
        case_of(
            "imported.json",
            "imported_boundary.structural.an_unreadable_reporting_lines_it_never_read"
        )
        .verdict["rust"]
            .outcome,
        "reject",
    );
}

/// Omitted keys stay omitted.
///
/// `unanswered`, `tunel_origin` and `unreadable_lines` are read on the phone by
/// *presence*: a marker written as `null` or `false` would have every imported
/// record drawn as the operator's, every turn drawn as unanswered, or every
/// transcript claiming lines it read fine. So a body writing one is a different
/// record — which the vectors say twice over, once by a mutant's verdict and
/// once by what a reader hands back.
#[test]
fn a_key_this_writer_omits_is_a_different_record_when_it_is_written() {
    let plain = case_of("imported.json", "imported_record.said")
        .input
        .json
        .clone();
    assert_eq!(plain.get("tunel_origin"), None);
    assert_eq!(plain.get("unanswered"), None);

    // Present-and-null parses and comes back omitted, so the bytes that went in
    // are not the bytes that come out.
    let with_null = with(&plain, "/at", json!(WHEN)); // keeps `plain` a valid base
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

    // The other marker is a bool, and null is not one: written that way the
    // record does not parse at all.
    assert_eq!(
        case_of("imported.json", "imported_record.dangling.null.unanswered").verdict["rust"]
            .outcome,
        "reject",
    );
    // And written `false` it parses and comes back omitted, which is the same
    // statement from the other side.
    let mut explicit = plain.as_object().expect("an object").clone();
    explicit.insert("unanswered".into(), json!(false));
    let parsed: ImportedRecord =
        serde_json::from_value(Value::Object(explicit)).expect("an explicit false still parses");
    assert_eq!(
        serde_json::to_value(&parsed).expect("a record serializes"),
        plain,
    );

    // The third one is a count, and a transcript read whole must not claim
    // lines it could not read.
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

/// An imported record cannot claim to have been witnessed, and a witnessed one
/// cannot claim to have been imported.
///
/// `type` is the one field a reader dispatches on, and it is the whole of what
/// tells an agent reading a trace which of the two it is holding.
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

/// The card the phone draws arrives under one of three words and no other.
///
/// The app has a branch per word and nothing for a fourth, and this is the one
/// screen whose text talks a person into granting authority — a word it has no
/// branch for renders as nothing there.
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

// ------------------------------------------------------------------ helpers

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
