//! Conformance vectors for the wire shapes this crate owns, generated from the
//! types and checked in beside this file.
//!
//! The format is documented once, in `tests/vectors/README.md`, because other
//! generators and a TypeScript reader are written against it. This comment
//! explains why this file exists and which mistakes it guards against.
//!
//! ## Why vectors rather than generated types
//!
//! Rust is the source of truth for this protocol and TypeScript implements
//! the other end. A derive macro emitting TypeScript would add a proc-macro to
//! this crate's deliberately narrow, auditable dependency graph and would
//! still produce only *types*, while the defects these vectors target are
//! runtime ones: a field of the wrong type read through a default and acted
//! on. So each language keeps its own hand-written parser, and shared
//! exemplars check that they agree. **This crate gains no dependency**, which
//! is the reason for this design.
//!
//! ## What is generated, and what is declared
//!
//! An exemplar is built by constructing the Rust value and serializing it, so
//! it is the bytes a writer emits rather than a hand-typed fixture. Every
//! must-reject case is then derived from an exemplar mechanically (drop a
//! field, retype it, null it, empty it, add an unknown field) at every path in
//! it, and **the verdict is computed by running the real parser**, never
//! written by hand. If this crate stops requiring a field, the verdict and the
//! file change, and the drift test fails.
//!
//! Two things are declared rather than derived, and both are kept short: a
//! list of *structural* faults per suite that concern no single field (bytes
//! that are not an object, a key written twice, a version too new), and the
//! table of places where the **client is less strict than this crate**, which
//! no Rust test can measure. Each entry in that table is a claim about the
//! other language, and the TypeScript suite reading these files checks it, so
//! a wrong entry makes that suite fail.
//!
//! ## Writer and reader differ in strictness, and the file records it per side
//!
//! `Heartbeat::t` is required here, while the client's `parseHeartbeat` cannot
//! fail. `ChatAck::delivered` is strictly boolean here, while the client's
//! `parseAck` does not read it. Both differences are deliberate: a client that
//! refused a heartbeat would also suppress the "kill switch may be down"
//! warning, with no test failing. A must-reject exemplar therefore **belongs
//! to a side**, and every case carries a verdict per side. A single shared
//! reject list would force one side to be weakened to pass the gate.
//!
//! ## Regenerating
//!
//! ```text
//! TUNEL_UPDATE_VECTORS=1 cargo test -p proto --test vectors
//! ```
//!
//! Then read the diff. A change to it is a change to the protocol, and the
//! files are checked in so that review sees that diff.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use proto::action::{
    ApprovalResponse, ApprovalTargetKind, CancelNative, Compact, Deploy, DeployEnroll,
    DictateBegin, Forget, ForgetMany, Launch, LaunchModels, OpenApp, Preview, Resume, RevokeDevice,
    RootDecision, RootResponse, SetHarnessModel, SignedAction, Stop, StopMode, UsageLimits,
    WriteFile,
};
use proto::app::AppRefusal;
use proto::dictation::{
    DictationFailed, DictationFailureReason, DictationFailureStage, DictationFinal,
    DictationPartial, DictationReady,
};
use proto::frame::{decode, Frame, ProtoError, PROTO_V};
use proto::harness::Harness;
use proto::link::{RefusalReason, RefusedCommand};
use proto::payload::{
    Activity, ApprovalAck, CancelNativeAck, ChatAck, CommandAck, DeviceList, DeviceRow, Entry,
    ExecutionKind, FileEntry, FileListing, FileWindow, ForgetManyAck, ForgetManyResult,
    FoundTranscript, Heartbeat, LaunchAck, Listing, ModelRow, NativeCapabilities,
    NativeExecutionScope, NativeState, NotifyState, PayloadError, PreviewReady, PreviewRefused,
    Refused, ResidentExited, ResidentOrigin, RevokeAck, ServerPayload, FOUND_TRANSCRIPT_REFUSALS,
};
use proto::payload::{
    AppReady, AppRefused, CloseApp, RenameDevice, RenameRefusal, RenameRefused, RequestRefused,
    CLOSE_APP, RENAME_DEVICE,
};
use proto::payload::{FileWrite, WriteOutcome, WriteRefusal};
use proto::payload::{
    FinishedChildEntry, FinishedChildRow, FinishedChildrenAnswer, ResolvePaths, ResolvePathsAnswer,
    ResolvedPath, MAX_NONCE_BYTES, MAX_RESOLVE_CANDIDATES, MAX_RESOLVE_CANDIDATE_BYTES,
    RESOLVE_PATHS,
};
use proto::payload::{HarnessLimits, UsageLimits as UsageLimitsBody, Window};
use proto::payload::{LaunchModelEntry, LaunchModelsAnswer, LaunchRefusal, ModelPlace};
use proto::testing::vectors::{label, walk, with, with_surplus, without, wrong_type};
use serde::Serialize;
use serde_json::{json, Value};

/// The format version. Bumped when a reader would have to change to keep
/// reading these files; see `tests/vectors/README.md`.
const FORMAT: &str = "tunel-vectors/1";

/// The generator that wrote the files. Each file records it, so a reader can
/// find the code that defines the file's shape.
const GENERATOR: &str = "crates/proto/tests/vectors.rs";

/// The directory this generator owns under `tests/vectors/`. Each generator
/// writes its own directory, so no generator needs another's file list.
const OWNED_DIR: &str = "proto";

/// The field an unknown-field case adds. Every case uses this spelling, so a
/// reader can recognise the case without parsing its id.
const SURPLUS_FIELD: &str = "a_field_from_a_later_server";

// ---------------------------------------------------------------- the format

#[derive(Serialize)]
struct Suite {
    format: &'static str,
    suite: &'static str,
    generator: &'static str,
    surface: &'static str,
    /// `json` means a parser receives the case's `input.json`. `text` means
    /// it receives `input.text` verbatim, because the bytes carry meaning the
    /// value does not: a signature covers a string, and a key written twice
    /// remains in the bytes but not in a parsed value.
    subject: &'static str,
    signed: bool,
    /// Whether unknown fields are refused, set per surface rather than for
    /// the whole protocol.
    unknown_fields: &'static str,
    /// The languages that check this suite. A side is listed only where it
    /// has a reader for the surface. Adding a side means adding a table entry
    /// and regenerating.
    sides: Vec<&'static str>,
    /// Where the sides deliberately disagree, and why.
    asymmetries: Vec<Asymmetry>,
    shapes: BTreeMap<&'static str, ShapeInfo>,
    cases: Vec<Case>,
}

#[derive(Serialize)]
struct Asymmetry {
    shape: &'static str,
    /// A JSON pointer into the shape, a pointer ending in `/*` for that
    /// pointer and everything below it, or `*` for the whole shape. Copied
    /// from [`Leniency::path`].
    path: &'static str,
    rejected_by: Vec<&'static str>,
    accepted_by: Vec<&'static str>,
    why: &'static str,
}

#[derive(Serialize)]
struct ShapeInfo {
    /// The frame kinds that carry this shape. Empty where the shape is not a
    /// frame body.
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
    #[serde(skip_serializing_if = "Option::is_none")]
    json: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

#[derive(Serialize, PartialEq, Eq, Debug)]
struct Verdict {
    outcome: &'static str,
    /// The refusal class, in the refusing side's own closed vocabulary. It is
    /// computed by running the parser, never written by hand. A side without
    /// such a vocabulary omits it.
    #[serde(skip_serializing_if = "Option::is_none")]
    fault: Option<&'static str>,
}

impl Input {
    fn json(value: Value) -> Self {
        Self {
            json: Some(value),
            text: None,
        }
    }

    fn text(bytes: impl Into<String>) -> Self {
        Self {
            json: None,
            text: Some(bytes.into()),
        }
    }

    /// The artefact as one string, for deduplication only.
    fn key(&self) -> String {
        match (&self.json, &self.text) {
            (Some(v), None) => format!("json:{v}"),
            (None, Some(t)) => format!("text:{t}"),
            _ => unreachable!("a case carries exactly one artefact"),
        }
    }
}

const ACCEPT: Verdict = Verdict {
    outcome: "accept",
    fault: None,
};

fn reject(fault: &'static str) -> Verdict {
    Verdict {
        outcome: "reject",
        fault: Some(fault),
    }
}

// ---------------------------------------------------- the shapes and probes

/// A real parser, as the derivation calls it. `None` means the input was
/// accepted, and `Some(word)` is the refusal class in the refusing side's own
/// closed vocabulary.
type Probe = Box<dyn Fn(&Input) -> Option<&'static str>>;

struct ShapeSpec {
    name: &'static str,
    kinds: Vec<&'static str>,
    note: &'static str,
    /// Named exemplars, each the serialization of a constructed Rust value.
    exemplars: Vec<(&'static str, Value)>,
    probe: Probe,
    /// Faults that concern no single field of any exemplar.
    structural: Vec<(&'static str, Input)>,
}

fn payload_fault(err: &PayloadError) -> &'static str {
    match err {
        PayloadError::Piece { .. } => "piece",
        PayloadError::WrongKind { .. } => "wrong_kind",
        PayloadError::NoBody { .. } => "no_body",
        PayloadError::Malformed { .. } => "malformed",
        PayloadError::Empty { .. } => "empty",
        PayloadError::Invalid { .. } => "invalid",
    }
}

/// A server→device body, read the way a device reads one it already knows the
/// kind of. The envelope around it is a suite of its own.
fn payload_probe<P: ServerPayload + 'static>() -> Probe {
    Box::new(|input| {
        let body = input.json.as_ref().expect("a body case carries json");
        match P::from_body(body) {
            Ok(_) => None,
            Err(err) => Some(payload_fault(&err)),
        }
    })
}

/// A signed payload, read from the exact bytes a signature covers.
fn action_probe(input: &Input) -> Option<&'static str> {
    let payload = input.text.as_ref().expect("a signed case carries text");
    match SignedAction::from_payload_str(payload) {
        Ok(_) => None,
        Err(err) => Some(err.reason().as_wire()),
    }
}

/// The envelope, read the way the link reads one off the wire.
fn frame_probe(input: &Input) -> Option<&'static str> {
    let value = input.json.as_ref().expect("an envelope case carries json");
    let bytes = serde_json::to_vec(value).expect("a value re-serializes");
    match decode(&bytes) {
        Ok(_) => None,
        Err(ProtoError::Json(_)) => Some("json"),
        Err(ProtoError::Version(_)) => Some("version"),
    }
}

fn body_of<P: ServerPayload>(value: P) -> Value {
    value.to_body()
}

/// One exemplar per refusal word and one per refused command, named after the
/// pair it carries.
///
/// **Why the two vocabularies need exemplars**: the phone renders a refusal
/// from its own tables, `REFUSED_COMMAND` and `REFUSAL_REASON` in
/// `pwa/src/model/trace-rows.ts`, and `COMMAND_WORDS` and `REASON_WORDS` in
/// `pwa/src/model/refusals.ts`. Both tables fall back rather than refuse, so a
/// word missing from one loses the operator's sentence and no test fails. The
/// TypeScript walk checks the tables against one exemplar per word.
///
/// **Zipped rather than crossed.** Crossing every command with every reason
/// would produce their product of bodies, each deriving a mutant per field,
/// and none would test anything the zip does not: the vocabulary is what is
/// pinned, and no reader on either side treats a pair as more than its two
/// words. The walk is as long as the longer list, so every word of both lists
/// appears whichever list is longer.
///
/// The lists are [`RefusedCommand::ALL`] and [`RefusalReason::ALL`], pinned by
/// `the_refusal_vocabularies_are_closed_lists` below. A variant added to
/// either enum but not to its list makes that test **fail to compile**, and a
/// variant added to both becomes an exemplar here without further code.
fn refusal_pairs() -> Vec<(&'static str, RefusedCommand, RefusalReason)> {
    let commands = RefusedCommand::ALL;
    let reasons = RefusalReason::ALL;
    (0..commands.len().max(reasons.len()))
        .map(|i| {
            let command = commands[i % commands.len()];
            let because = reasons[i % reasons.len()];
            // Exemplar names are `&'static str` throughout this file, so a
            // name built from two wire words is leaked to get that lifetime.
            // Leaking is acceptable in a generator that runs once and exits,
            // and avoids widening the type on every literal in two generators.
            let name: &'static str =
                Box::leak(format!("{}_{}", command.as_wire(), because.as_wire()).into_boxed_str());
            (name, command, because)
        })
        .collect()
}

/// A whole page, a page that skipped a line too large to send, and one
/// refusal per word of [`FOUND_TRANSCRIPT_REFUSALS`]. The app's sentence table
/// is checked against these words in both directions.
fn found_transcript_exemplars() -> Vec<(&'static str, Value)> {
    let id = "found/tunel-a1b2/4242-987654";
    let mut out = vec![
        (
            "page",
            body_of(FoundTranscript {
                model_id: id.into(),
                records: vec![
                    json!({"type": "user", "message": {"role": "user", "content": [
                        {"type": "text", "text": "hi"}]},
                        "timestamp": "2026-10-27T10:00:00.000Z", "typed": true}),
                    json!({"type": "assistant", "message": {"role": "assistant", "content": [
                        {"type": "text", "text": "hello"}]},
                        "timestamp": "2026-10-27T10:00:01.000Z", "typed": false}),
                ],
                from: 0,
                end: 8_192,
                size: 12_288,
                too_large: None,
                refused: None,
                nonce: Some("n1".into()),
            }),
        ),
        (
            "stepped",
            body_of(FoundTranscript {
                model_id: id.into(),
                records: vec![],
                from: 4_096,
                end: 8_192,
                size: 8_192,
                too_large: Some(1),
                refused: None,
                nonce: Some("n1".into()),
            }),
        ),
    ];
    for word in FOUND_TRANSCRIPT_REFUSALS {
        // Named after the word, and leaked for the reason given in
        // `refusal_pairs`.
        let name: &'static str = Box::leak(format!("refused_{word}").into_boxed_str());
        out.push((
            name,
            body_of(FoundTranscript {
                model_id: id.into(),
                records: vec![],
                from: 0,
                end: 0,
                size: 0,
                too_large: None,
                refused: Some((*word).into()),
                nonce: Some("n1".into()),
            }),
        ));
    }
    out
}

fn payload_shapes() -> Vec<ShapeSpec> {
    vec![
        ShapeSpec {
            name: "command_ack",
            kinds: CommandAck::KINDS.to_vec(),
            note: "the one shape a stop, a resume and a forget all answer with",
            exemplars: vec![(
                "stopped",
                body_of(CommandAck {
                    model_id: "tunel-a1b2".into(),
                    nonce: "n1".into(),
                    result: "stopped".into(),
                }),
            )],
            probe: payload_probe::<CommandAck>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "cancel_native_ack",
            kinds: CancelNativeAck::KINDS.to_vec(),
            note: "the correlated outcome for one fenced native cancellation request",
            exemplars: vec![(
                "pending",
                body_of(CancelNativeAck {
                    model_id: "native-0123456789abcdef".into(),
                    native_generation: 4,
                    nonce: "n-cancel".into(),
                    result: "pending".into(),
                }),
            )],
            probe: payload_probe::<CancelNativeAck>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "forget_many_ack",
            kinds: ForgetManyAck::KINDS.to_vec(),
            note: "the ordered per-resident outcomes correlated to one bulk forget",
            exemplars: vec![(
                "partial",
                body_of(ForgetManyAck {
                    nonce: "n1".into(),
                    results: vec![
                        ForgetManyResult {
                            model_id: "tunel-a1b2".into(),
                            result: "removed".into(),
                        },
                        ForgetManyResult {
                            model_id: "tunel-c3d4".into(),
                            result: "has-children".into(),
                        },
                    ],
                }),
            )],
            probe: payload_probe::<ForgetManyAck>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "chat_ack",
            kinds: ChatAck::KINDS.to_vec(),
            note: "whether typed words reached the resident, and why not when they did not",
            exemplars: vec![
                (
                    "delivered",
                    body_of(ChatAck {
                        model_id: "tunel-a1b2".into(),
                        nonce: "n1".into(),
                        delivered: true,
                        // Serialized as an explicit null rather than omitted:
                        // the field is part of the shape even when there is
                        // no reason to give.
                        reason: None,
                    }),
                ),
                (
                    "undelivered",
                    body_of(ChatAck {
                        model_id: "tunel-a1b2".into(),
                        nonce: "n2".into(),
                        delivered: false,
                        reason: Some("the resident is not running".into()),
                    }),
                ),
            ],
            probe: payload_probe::<ChatAck>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "launch_ack",
            kinds: LaunchAck::KINDS.to_vec(),
            note: "an id when a resident started, a displayable reason when none did",
            exemplars: vec![
                (
                    "started",
                    body_of(LaunchAck {
                        nonce: "n1".into(),
                        result: "started".into(),
                        model_id: Some("tunel-a1b2".into()),
                        reason: None,
                    }),
                ),
                (
                    "refused",
                    body_of(LaunchAck {
                        nonce: "n1".into(),
                        result: "refused".into(),
                        model_id: None,
                        reason: Some("no such directory".into()),
                    }),
                ),
            ]
            .into_iter()
            // One exemplar per closed launch refusal word, named
            // `refused_<word>`. The phone has a sentence for each word and is
            // checked against these.
            .chain(LaunchRefusal::ALL.iter().map(|word| {
                let name: &'static str =
                    Box::leak(format!("refused_{}", word.as_wire()).into_boxed_str());
                (
                    name,
                    body_of(LaunchAck {
                        nonce: "n2".into(),
                        result: "refused".into(),
                        model_id: None,
                        reason: Some(word.as_wire().into()),
                    }),
                )
            }))
            .collect(),
            probe: payload_probe::<LaunchAck>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "launch_models_answer",
            kinds: LaunchModelsAnswer::KINDS.to_vec(),
            note: "the models one harness row offers at launch, which were used recently, and \
                   the one the wheel opens on when none was; or that the list did not answer",
            exemplars: vec![
                (
                    "claude",
                    body_of(LaunchModelsAnswer {
                        nonce: "n1".into(),
                        models: vec![
                            LaunchModelEntry {
                                id: "opus".into(),
                                label: "opus".into(),
                                place: None,
                            },
                            LaunchModelEntry {
                                id: "sonnet".into(),
                                label: "sonnet".into(),
                                place: None,
                            },
                            LaunchModelEntry {
                                id: "haiku".into(),
                                label: "haiku".into(),
                                place: None,
                            },
                            LaunchModelEntry {
                                id: "fable".into(),
                                label: "fable".into(),
                                place: None,
                            },
                        ],
                        recent: vec![],
                        default: Some("opus".into()),
                        unreachable: false,
                    }),
                ),
                (
                    "ollama",
                    body_of(LaunchModelsAnswer {
                        nonce: "n2".into(),
                        models: vec![
                            LaunchModelEntry {
                                id: "gemma4:e4b".into(),
                                label: "gemma4:e4b".into(),
                                place: Some(ModelPlace::Local),
                            },
                            LaunchModelEntry {
                                id: "glm-5.3:cloud".into(),
                                label: "glm-5.3".into(),
                                place: Some(ModelPlace::Cloud),
                            },
                        ],
                        recent: vec!["glm-5.3:cloud".into()],
                        default: Some("gemma4:e4b".into()),
                        unreachable: false,
                    }),
                ),
                (
                    "unreachable",
                    body_of(LaunchModelsAnswer {
                        nonce: "n3".into(),
                        models: vec![],
                        recent: vec![],
                        default: None,
                        unreachable: true,
                    }),
                ),
            ],
            probe: payload_probe::<LaunchModelsAnswer>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "file_write",
            kinds: FileWrite::KINDS.to_vec(),
            note: "what became of one part of a save: held for the rest of the upload, the whole \
                   text written, nothing written because the file changed on disk, or refused \
                   with one of a closed set of words; a hash only on saved and changed, a reason \
                   only on refused",
            exemplars: [
                ("received", WriteOutcome::Received, None, None),
                ("saved", WriteOutcome::Saved, Some("a".repeat(64)), None),
                ("changed", WriteOutcome::Changed, Some("b".repeat(64)), None),
            ]
            .into_iter()
            .chain(WriteRefusal::ALL.into_iter().map(|word| {
                let name: &'static str = Box::leak(
                    format!(
                        "refused_{}",
                        serde_json::to_value(word).unwrap().as_str().unwrap()
                    )
                    .into_boxed_str(),
                );
                (name, WriteOutcome::Refused, None, Some(word))
            }))
            .map(|(name, outcome, sha256, reason)| {
                (
                    name,
                    body_of(FileWrite {
                        model_id: "tunel-a1b2".into(),
                        path: "src/main.rs".into(),
                        upload_id: "0a1b2c".into(),
                        part: 2,
                        outcome,
                        sha256,
                        reason,
                        nonce: "n1".into(),
                    }),
                )
            })
            .collect(),
            probe: payload_probe::<FileWrite>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "finished_children_answer",
            kinds: FinishedChildrenAnswer::KINDS.to_vec(),
            note: "one serialized-byte-bounded page of hidden direct children, or one current row, absence, or retry result per requested id",
            exemplars: vec![
                (
                    "list_slim",
                    body_of(FinishedChildrenAnswer::list(
                        "n-finished-list".into(),
                        "".into(),
                        vec![FinishedChildRow {
                            row: serde_json::from_value(json!({
                                "id": "child", "state": "completed", "last_activity": 7,
                                "parent_id": "owner", "execution_kind": "native",
                                "native_state": "completed", "native_generation": 4
                            })).unwrap(),
                            slim: true,
                        }],
                        2,
                        Some("7:child".into()),
                    )),
                ),
                (
                    "ids",
                    body_of(FinishedChildrenAnswer::ids(
                        "n-finished-ids".into(),
                        "opaque".into(),
                        vec![
                            FinishedChildEntry::row(FinishedChildRow {
                                row: serde_json::from_value(json!({
                                    "id": "child", "state": "completed", "last_activity": 7
                                })).unwrap(),
                                slim: false,
                            }),
                            FinishedChildEntry::absent("gone".into()),
                            FinishedChildEntry::retry("other-tree".into()),
                        ],
                    )),
                ),
                // Rows that set every field the device reads. The two
                // exemplars above omit most of them, and a field no exemplar
                // sets gets no generated mutation.
                (
                    "list_full_independent",
                    body_of(FinishedChildrenAnswer::list(
                        "n-finished-full-a".into(),
                        "".into(),
                        vec![FinishedChildRow { row: serde_json::from_value(json!({
                                "id": "child-full", "state": "completed", "last_activity": 8,
                                "dir": "/srv/work/e", "created_at": 6, "name": "reviewer",
                                "reason": "finished its task", "pending_approvals": 1,
                                "finished_children": 3, "failed_children": 1,
                                "finished_generation": "f6d5fb11486a88949b4074e13abcb94a",
                                "harness": "codex", "provider": "ollama",
                                "context_pct": 42, "context_used": 84_000, "context_window": 200_000,
                                "context_threshold_pct": 92,
                                "harness_model": "qwen3:0.6b", "harness_models": ["qwen3:0.6b"],
                                "harness_model_entries": [{"id": "qwen3:0.6b", "label": "qwen3:0.6b",
                                                           "resolved": "qwen3:0.6b"}],
                                "stopping": true, "stopping_note": "waiting for a child process to exit",
                                "workspace_id": "workspace-a1b2", "workspace_label": "work",
                                "parent_id": "owner", "origin": "tunel-spawned",
                                "capabilities": { "can_spawn": true, "coordinator": false }
                            })).unwrap(), slim: false }],
                        1,
                        None,
                    )),
                ),
                (
                    "list_full_native",
                    body_of(FinishedChildrenAnswer::list(
                        "n-finished-full-b".into(),
                        "".into(),
                        vec![FinishedChildRow { row: serde_json::from_value(json!({
                                "id": "native-0123456789abcdef", "state": "completed",
                                "last_activity": 9, "dir": "", "created_at": 7,
                                "name": "claude-code \u{b7} 0123",
                                "parent_id": "owner", "origin": "native", "execution_kind": "native",
                                "execution_owner_id": "owner", "authority_owner_id": "owner",
                                "execution_scope": "remote", "native_state": "completed",
                                "native_generation": 4, "native_task_label": "astra_pwa_correction",
                                "native_capabilities": {
                                    "compaction": false, "context_usage": false,
                                    "cooperative_cancel": false, "direct_input": true,
                                    "file_root": false, "model_selection": false
                                },
                                "workspace_id": "workspace-a1b2", "workspace_label": "work"
                            })).unwrap(), slim: false }],
                        1,
                        None,
                    )),
                ),
                (
                    "ids_full_independent",
                    body_of(FinishedChildrenAnswer::ids(
                        "n-finished-ids-full-a".into(),
                        "opaque".into(),
                        vec![FinishedChildEntry::row(FinishedChildRow { row: serde_json::from_value(json!({
                                "id": "child-full", "state": "completed", "last_activity": 8,
                                "dir": "/srv/work/e", "created_at": 6, "name": "reviewer",
                                "reason": "finished its task", "pending_approvals": 1,
                                "finished_children": 3, "failed_children": 1,
                                "finished_generation": "f6d5fb11486a88949b4074e13abcb94a",
                                "harness": "codex", "provider": "ollama",
                                "context_pct": 42, "context_used": 84_000, "context_window": 200_000,
                                "context_threshold_pct": 92,
                                "harness_model": "qwen3:0.6b", "harness_models": ["qwen3:0.6b"],
                                "harness_model_entries": [{"id": "qwen3:0.6b", "label": "qwen3:0.6b",
                                                           "resolved": "qwen3:0.6b"}],
                                "stopping": true, "stopping_note": "waiting for a child process to exit",
                                "workspace_id": "workspace-a1b2", "workspace_label": "work",
                                "parent_id": "owner", "origin": "tunel-spawned",
                                "capabilities": { "can_spawn": true, "coordinator": false }
                            })).unwrap(), slim: false })],
                    )),
                ),
                (
                    "ids_full_native",
                    body_of(FinishedChildrenAnswer::ids(
                        "n-finished-ids-full-b".into(),
                        "opaque".into(),
                        vec![FinishedChildEntry::row(FinishedChildRow { row: serde_json::from_value(json!({
                                "id": "native-0123456789abcdef", "state": "completed",
                                "last_activity": 9, "dir": "", "created_at": 7,
                                "name": "claude-code \u{b7} 0123",
                                "parent_id": "owner", "origin": "native", "execution_kind": "native",
                                "execution_owner_id": "owner", "authority_owner_id": "owner",
                                "execution_scope": "remote", "native_state": "completed",
                                "native_generation": 4, "native_task_label": "astra_pwa_correction",
                                "native_capabilities": {
                                    "compaction": false, "context_usage": false,
                                    "cooperative_cancel": false, "direct_input": true,
                                    "file_root": false, "model_selection": false
                                },
                                "workspace_id": "workspace-a1b2", "workspace_label": "work"
                            })).unwrap(), slim: true })],
                    )),
                ),
            ],
            probe: payload_probe::<FinishedChildrenAnswer>(),
            structural: vec![
                ("mixed_forms", Input::json(json!({
                    "nonce": "n", "finished_generation": "", "rows": [], "total": 0,
                    "entries": []
                }))),
                ("two_entry_results", Input::json(json!({
                    "nonce": "n", "finished_generation": "", "entries": [
                        { "id": "x", "absent": true, "retry": true }
                    ]
                }))),
                ("explicit_false_slim", Input::json(json!({
                    "nonce": "n", "finished_generation": "", "rows": [{
                        "id": "child", "state": "completed", "last_activity": 7,
                        "slim": false
                    }], "total": 1
                }))),
                ("explicit_false_entry_flags", Input::json(json!({
                    "nonce": "n", "finished_generation": "", "entries": [
                        { "id": "gone", "absent": true, "retry": false },
                        { "id": "later", "absent": false, "retry": true }
                    ]
                }))),
                ("max_nonce_and_cursor", Input::json(json!({
                    "nonce": "é".repeat(64), "finished_generation": "", "rows": [],
                    "total": 0,
                    "next": format!("18446744073709551615:{}", "x".repeat(235))
                }))),
                ("nonce_over_byte_bound", Input::json(json!({
                    "nonce": format!("{}x", "é".repeat(64)), "finished_generation": "",
                    "rows": [], "total": 0
                }))),
                ("cursor_not_a_tuple", Input::json(json!({
                    "nonce": "n", "finished_generation": "", "rows": [], "total": 0,
                    "next": "bad"
                }))),
                ("cursor_empty_id", Input::json(json!({
                    "nonce": "n", "finished_generation": "", "rows": [], "total": 0,
                    "next": "1:"
                }))),
                ("cursor_over_u64", Input::json(json!({
                    "nonce": "n", "finished_generation": "", "rows": [], "total": 0,
                    "next": "18446744073709551616:child"
                }))),
                ("cursor_over_byte_bound", Input::json(json!({
                    "nonce": "n", "finished_generation": "", "rows": [], "total": 0,
                    "next": format!("18446744073709551615:{}", "x".repeat(236))
                }))),
            ],
        },
        ShapeSpec {
            name: "resolve_paths_answer",
            kinds: ResolvePathsAnswer::KINDS.to_vec(),
            note: "which of the candidates a device asked about are files: one result per \
                   candidate in the order asked, a root-relative path or null; or that the \
                   server was too busy to look, which says nothing about any of them",
            exemplars: vec![
                ("busy", body_of(ResolvePathsAnswer::busy("n1".into()))),
                (
                    "results",
                    body_of(ResolvePathsAnswer::results(
                        "n2".into(),
                        vec![
                            Some(ResolvedPath {
                                path: "crates/proto/src/payload.rs".into(),
                            }),
                            None,
                            Some(ResolvedPath {
                                path: "notes/a..b.md".into(),
                            }),
                        ],
                    )),
                ),
            ],
            probe: payload_probe::<ResolvePathsAnswer>(),
            structural: vec![
                (
                    "absolute_result",
                    Input::json(json!({ "nonce": "n1", "results": [{ "path": "/etc/passwd" }] })),
                ),
                (
                    "dotdot_result",
                    Input::json(json!({ "nonce": "n1", "results": [{ "path": "a/../../b" }] })),
                ),
                (
                    "busy_and_results",
                    Input::json(json!({ "nonce": "n1", "busy": true, "results": [] })),
                ),
            ],
        },
        ShapeSpec {
            name: "listing",
            kinds: Listing::KINDS.to_vec(),
            note: "one directory offered as a place to launch, and what a failed browse looks \
                   like on the same kind",
            exemplars: vec![
                (
                    "directory",
                    body_of(Listing {
                        path: "/srv/work/a".into(),
                        parent: Some("/srv/work".into()),
                        root: Some("/srv/work".into()),
                        here_sessions: Some(1),
                        entries: vec![Entry {
                            name: "b".into(),
                            sessions: 0,
                            modified: 1_700_000_000_000,
                        }],
                        error: None,
                        reason: None,
                        nonce: Some("n1".into()),
                    }),
                ),
                (
                    "root",
                    body_of(Listing {
                        // The root has no parent, serialized as an explicit
                        // null, so the app offers no way up without computing
                        // containment itself.
                        path: "/srv/work".into(),
                        parent: None,
                        root: Some("/srv/work".into()),
                        here_sessions: Some(0),
                        entries: vec![],
                        error: None,
                        reason: None,
                        nonce: Some("n1".into()),
                    }),
                ),
                (
                    "failure",
                    body_of(Listing {
                        path: "/srv/work/gone".into(),
                        parent: None,
                        // The failure arm omits both fields, so a type
                        // requiring either would refuse every browse failure.
                        root: None,
                        here_sessions: None,
                        entries: vec![],
                        error: Some("no such directory".into()),
                        reason: None,
                        nonce: Some("n1".into()),
                    }),
                ),
            ].into_iter().chain(proto::payload::browse_refusal::ALL.iter().map(|&reason| {
                (reason, body_of(Listing {
                    path: "/srv/work/gone".into(),
                    parent: None,
                    root: None,
                    here_sessions: None,
                    entries: vec![],
                    error: Some("browse refused".into()),
                    reason: Some(reason.into()),
                    nonce: Some("n1".into()),
                }))
            })).collect(),
            probe: payload_probe::<Listing>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "heartbeat",
            kinds: Heartbeat::KINDS.to_vec(),
            note: "the liveness signal the kill switch is watched through",
            exemplars: vec![(
                "beat",
                body_of(Heartbeat {
                    t: 1_700_000_000_000,
                }),
            )],
            probe: payload_probe::<Heartbeat>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "activity",
            kinds: Activity::KINDS.to_vec(),
            note: "the activity map, which is the session list itself",
            exemplars: vec![
                (
                    "map",
                    body_of(Activity {
                        warnings: vec![],
                        models: vec![
                            ModelRow {
                                id: "tunel-a1b2".into(),
                                // The lifecycle's wire words are kebab-case,
                                // unlike the snake_case record subtypes.
                                state: "handed-off".into(),
                                last_activity: 1_700_000_000_000,
                                dir: "/srv/work/a".into(),
                                created_at: 1_699_000_000_000,
                                name: None,
                                workspace_id: None,
                                workspace_label: None,
                                parent_id: None,
                                origin: None,
                                capabilities: None,
                                execution_kind: None,
                                execution_owner_id: None,
                                authority_owner_id: None,
                                execution_scope: None,
                                native_state: None,
                                native_task_label: None,
                                native_generation: None,
                                native_capabilities: None,
                                reason: Some("the operator picked it up".into()),
                                pending_approvals: None,
                                harness: Harness::ClaudeCode,
                                context_pct: None,
                                context_used: None,
                                context_window: None,
                                context_threshold_pct: None,
                                harness_model: None,
                                harness_models: None,
                                harness_model_entries: None,
                                provider: None,
                                stopping: false,
                                stopping_note: None,
                                finished_children: 0,
                                failed_children: 0,
                                finished_generation: None,
                            },
                            ModelRow {
                                id: "tunel-c3d4".into(),
                                state: "running".into(),
                                last_activity: 1_700_000_000_001,
                                dir: "/srv/work/b".into(),
                                created_at: 1_699_000_000_001,
                                name: None,
                                workspace_id: None,
                                workspace_label: None,
                                parent_id: None,
                                origin: None,
                                capabilities: None,
                                execution_kind: None,
                                execution_owner_id: None,
                                authority_owner_id: None,
                                execution_scope: None,
                                native_state: None,
                                native_task_label: None,
                                native_generation: None,
                                native_capabilities: None,
                                reason: None,
                                pending_approvals: Some(2),
                                harness: Harness::ClaudeCode,
                                context_pct: None,
                                context_used: None,
                                context_window: None,
                                context_threshold_pct: None,
                                harness_model: None,
                                harness_models: None,
                                harness_model_entries: None,
                                provider: None,
                                // A stop the control plane ordered that has
                                // not completed, with the note naming what
                                // delays it. An exemplar carries both fields
                                // so the derived cases cover them.
                                stopping: true,
                                stopping_note: Some("waiting for a child process to exit".into()),
                                finished_children: 4,
                                failed_children: 2,
                                finished_generation: Some(
                                    "f6d5fb11486a88949b4074e13abcb94a".into(),
                                ),
                            },
                            ModelRow {
                                id: "native-0123456789abcdef".into(),
                                state: "running".into(),
                                last_activity: 1_700_000_000_002,
                                dir: String::new(),
                                created_at: 1_699_000_000_002,
                                name: Some("claude-code · 0123".into()),
                                workspace_id: Some("workspace-a1b2".into()),
                                workspace_label: Some("work".into()),
                                parent_id: Some("tunel-a1b2".into()),
                                origin: Some(ResidentOrigin::Native),
                                capabilities: Some(proto::payload::ResidentCapabilities {
                                    coordinator: false,
                                    can_spawn: false,
                                }),
                                execution_kind: Some(ExecutionKind::Native),
                                execution_owner_id: Some("tunel-a1b2".into()),
                                authority_owner_id: Some("tunel-a1b2".into()),
                                execution_scope: Some(NativeExecutionScope::Remote),
                                native_state: Some(NativeState::Running),
                                native_task_label: Some("astra_pwa_correction".into()),
                                native_generation: Some(4),
                                native_capabilities: Some(NativeCapabilities {
                                    direct_input: true,
                                    cooperative_cancel: false,
                                    context_usage: false,
                                    model_selection: false,
                                    compaction: false,
                                    file_root: false,
                                }),
                                reason: None,
                                pending_approvals: None,
                                harness: Harness::ClaudeCode,
                                context_pct: None,
                                context_used: None,
                                context_window: None,
                                context_threshold_pct: None,
                                harness_model: None,
                                harness_models: None,
                                harness_model_entries: None,
                                provider: None,
                                stopping: false,
                                stopping_note: None,
                                finished_children: 0,
                                failed_children: 0,
                                finished_generation: None,
                            },
                        ],
                    }),
                ),
                (
                    "found",
                    // A Claude Code process a resident started with a shell
                    // command. Only `origin: found` distinguishes it. It
                    // carries no `native_task_label`, whose `[a-z0-9_-]`
                    // alphabet cannot hold the label the app draws, and every
                    // capability is off.
                    body_of(Activity {
                        warnings: vec![],
                        models: vec![ModelRow {
                            id: "found/tunel-a1b2/4242-987654".into(),
                            state: "running".into(),
                            last_activity: 1_700_000_000_003,
                            dir: String::new(),
                            created_at: 1_699_000_000_003,
                            name: Some("isatools".into()),
                            workspace_id: Some("workspace-a1b2".into()),
                            workspace_label: Some("work".into()),
                            parent_id: Some("tunel-a1b2".into()),
                            origin: Some(ResidentOrigin::Found),
                            capabilities: Some(proto::payload::ResidentCapabilities {
                                coordinator: false,
                                can_spawn: false,
                            }),
                            execution_kind: Some(ExecutionKind::Native),
                            execution_owner_id: Some("tunel-a1b2".into()),
                            authority_owner_id: Some("tunel-a1b2".into()),
                            execution_scope: Some(NativeExecutionScope::OwnerUnit),
                            native_state: Some(NativeState::Running),
                            native_task_label: None,
                            native_generation: None,
                            native_capabilities: Some(NativeCapabilities {
                                direct_input: false,
                                cooperative_cancel: false,
                                context_usage: false,
                                model_selection: false,
                                compaction: false,
                                file_root: false,
                            }),
                            reason: None,
                            pending_approvals: None,
                            harness: Harness::ClaudeCode,
                            context_pct: None,
                            context_used: None,
                            context_window: None,
                            context_threshold_pct: None,
                            harness_model: None,
                            harness_models: None,
                            harness_model_entries: None,
                            provider: None,
                            stopping: false,
                            stopping_note: None,
                            finished_children: 0,
                            failed_children: 0,
                            finished_generation: None,
                        }],
                    }),
                ),
                (
                    "ollama_row",
                    body_of(Activity {
                        warnings: vec![],
                        models: vec![ModelRow {
                            id: "tunel-e5f6".into(),
                            state: "running".into(),
                            last_activity: 1_700_000_000_004,
                            dir: "/srv/work/c".into(),
                            created_at: 1_699_000_000_004,
                            name: None,
                            workspace_id: None,
                            workspace_label: None,
                            parent_id: None,
                            origin: None,
                            capabilities: None,
                            execution_kind: None,
                            execution_owner_id: None,
                            authority_owner_id: None,
                            execution_scope: None,
                            native_state: None,
                            native_task_label: None,
                            native_generation: None,
                            native_capabilities: None,
                            reason: None,
                            pending_approvals: None,
                            harness: Harness::Codex,
                            context_pct: None,
                            context_used: None,
                            context_window: None,
                            context_threshold_pct: None,
                            harness_model: Some("qwen3:0.6b".into()),
                            harness_models: None,
                            harness_model_entries: None,
                            provider: Some(proto::harness::Provider::Ollama),
                            stopping: false,
                            stopping_note: None,
                            finished_children: 0,
                            failed_children: 0,
                            finished_generation: None,
                        }],
                    }),
                ),
                // The context gauge and the model wheel read these fields, which
                // every other exemplar omits, so without this row no mutation
                // of them would be generated.
                (
                    "context_and_models",
                    body_of(Activity {
                        warnings: vec![],
                        models: vec![serde_json::from_value(json!({
                            "id": "tunel-g7h8", "state": "running",
                            "last_activity": 1_700_000_000_005_u64, "dir": "/srv/work/d",
                            "created_at": 1_699_000_000_005_u64,
                            "context_pct": 42, "context_used": 84_000, "context_window": 200_000,
                            "context_threshold_pct": 92,
                            "harness_model": "sonnet", "harness_models": ["sonnet", "opus"],
                            "harness_model_entries": [
                                {"id": "sonnet", "label": "Sonnet 5.5",
                                 "resolved": "claude-sonnet-5-5"},
                                {"id": "opus", "label": "Opus 5.5"}
                            ]
                        })).unwrap()],
                    }),
                ),
                (
                    "empty",
                    body_of(Activity {
                        models: vec![],
                        warnings: vec![],
                    }),
                ),
                (
                    "disk-warning",
                    body_of(Activity {
                        models: vec![],
                        warnings: vec![proto::payload::DiskWarning {
                            kind: proto::payload::DiskWarningKind::Disk,
                            path: "/srv/work".into(),
                            available_bytes: 15 * 1024 * 1024 * 1024,
                            total_bytes: 100 * 1024 * 1024 * 1024,
                            level: proto::payload::DiskWarningLevel::Warning,
                        }],
                    }),
                ),
            ],
            probe: payload_probe::<Activity>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "resident_exited",
            kinds: ResidentExited::KINDS.to_vec(),
            note: "a resident's harness ended",
            exemplars: vec![
                (
                    "coded",
                    body_of(ResidentExited {
                        model_id: "tunel-a1b2".into(),
                        code: Some(1),
                    }),
                ),
                (
                    "closed",
                    body_of(ResidentExited {
                        // The shim path reports no exit code, as an explicit
                        // null. Zero would claim a clean exit that nobody
                        // observed.
                        model_id: "tunel-a1b2".into(),
                        code: None,
                    }),
                ),
            ],
            probe: payload_probe::<ResidentExited>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "approval_ack",
            kinds: ApprovalAck::KINDS.to_vec(),
            note: "the one ack that answers something other than the thing you asked for, so it \
                   names the request as well as the nonce",
            exemplars: vec![(
                "resolved",
                body_of(ApprovalAck {
                    model_id: "tunel-a1b2".into(),
                    request_id: "r1".into(),
                    nonce: "n1".into(),
                    result: "resolved".into(),
                }),
            )],
            probe: payload_probe::<ApprovalAck>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "notify_state",
            kinds: NotifyState::KINDS.to_vec(),
            note: "which sessions one device asked to be told about, echoed whole on every change",
            exemplars: vec![
                (
                    "two",
                    body_of(NotifyState {
                        models: vec!["tunel-a1b2".into(), "tunel-c3d4".into()],
                    }),
                ),
                ("none", body_of(NotifyState { models: vec![] })),
            ],
            probe: payload_probe::<NotifyState>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "refused",
            kinds: Refused::KINDS.to_vec(),
            note: "a command turned away that had no session to be recorded against, so it rides \
                   control instead of a trace; one exemplar per word of each of the two closed \
                   sets it is minted from, because the phone reads both through tables of its own",
            // Built from the two closed sets it is carried as on the internal
            // link, never from free text: for a surplus field, the parser's
            // error message contains text the sender chose.
            exemplars: refusal_pairs()
                .into_iter()
                .map(|(name, command, because)| (name, body_of(Refused::new(command, because))))
                // One more exemplar carries the refused command's nonce. A
                // refusal of a payload that parsed keeps the nonce so the
                // requesting device can match the refusal to its request.
                .chain([(
                    "launch_models_stale_with_nonce",
                    body_of(
                        Refused::new(RefusedCommand::LaunchModels, RefusalReason::Stale)
                            .carrying(Some("0a1b2c3d4e5f6071")),
                    ),
                )])
                .collect(),
            probe: payload_probe::<Refused>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "file_listing",
            kinds: FileListing::KINDS.to_vec(),
            note: "one directory inside a resident's working directory, and what a read that \
                   failed looks like on the same kind",
            exemplars: vec![
                (
                    "directory",
                    body_of(FileListing {
                        model_id: "tunel-a1b2".into(),
                        native: None,
                        // The path is relative to the session root, so no
                        // path the phone holds can name anything above the
                        // resident's own directory.
                        path: "src".into(),
                        entries: vec![FileEntry {
                            name: "main.rs".into(),
                            kind: "file".into(),
                            size: 128,
                            modified: 1_700_000_000_000,
                        }],
                        truncated: None,
                        error: None,
                        nonce: Some("n1".into()),
                    }),
                ),
                (
                    "capped",
                    body_of(FileListing {
                        model_id: "tunel-a1b2".into(),
                        native: None,
                        path: "node_modules".into(),
                        entries: vec![FileEntry {
                            name: "a".into(),
                            kind: "dir".into(),
                            size: 4096,
                            modified: 1_700_000_000_000,
                        }],
                        // `truncated` is omitted when nothing was left out,
                        // so readers need no special case for an ordinary
                        // listing.
                        truncated: Some(3_141),
                        error: None,
                        nonce: Some("n1".into()),
                    }),
                ),
                (
                    "failure",
                    body_of(FileListing {
                        model_id: "tunel-a1b2".into(),
                        native: None,
                        path: "gone".into(),
                        entries: vec![],
                        truncated: None,
                        error: Some("no such directory".into()),
                        nonce: Some("n1".into()),
                    }),
                ),
            ],
            probe: payload_probe::<FileListing>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "file_window",
            kinds: FileWindow::KINDS.to_vec(),
            note: "a window of one file's text, cut on a character boundary, with enough about \
                   the whole file for the rail to place it",
            exemplars: vec![
                (
                    "window",
                    body_of(FileWindow {
                        model_id: "tunel-a1b2".into(),
                        native: None,
                        path: "src/main.rs".into(),
                        total: 4_096,
                        offset: 0,
                        length: 13,
                        first_line: Some(1),
                        text: "fn main() {}\n".into(),
                        refused: None,
                        nonce: Some("n1".into()),
                    }),
                ),
                (
                    "uncounted",
                    body_of(FileWindow {
                        // Above the line-count ceiling the server does not
                        // count lines, and the reader shows a percentage. The
                        // key is absent rather than zero, because a 1-based
                        // line number has no value meaning "unknown".
                        model_id: "tunel-a1b2".into(),
                        native: None,
                        path: "vendor/bundle.js".into(),
                        total: 8_388_608,
                        offset: 24_576,
                        length: 24_576,
                        first_line: None,
                        text: "\u{2026}".into(),
                        refused: None,
                        nonce: Some("n1".into()),
                    }),
                ),
                (
                    "refused",
                    body_of(FileWindow {
                        model_id: "tunel-a1b2".into(),
                        native: None,
                        path: "assets/logo.png".into(),
                        total: 204_800,
                        offset: 0,
                        length: 0,
                        first_line: None,
                        text: String::new(),
                        // Set in place of the text: `not_text`, `unreadable`
                        // or `too_large`.
                        refused: Some("not_text".into()),
                        nonce: Some("n1".into()),
                    }),
                ),
            ],
            probe: payload_probe::<FileWindow>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "found_transcript",
            kinds: FoundTranscript::KINDS.to_vec(),
            note: "one page of a found Claude Code conversation, read-only, answered to the one \
                   device that asked; one refused exemplar per word, because the phone reads \
                   them through a sentence table of its own",
            exemplars: found_transcript_exemplars(),
            probe: payload_probe::<FoundTranscript>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "preview_refused",
            kinds: PreviewRefused::KINDS.to_vec(),
            note: "a nonce-correlated refusal before a preview capability is minted; unknown reason words use the client's fallback sentence",
            exemplars: ["not_found", "not_a_file", "too_large", "not_previewable", "unavailable"]
                .into_iter().map(|reason| (reason, body_of(PreviewRefused {
                    nonce: "n1".into(), reason: reason.into(),
                }))).collect(),
            probe: payload_probe::<PreviewRefused>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "preview_ready",
            kinds: PreviewReady::KINDS.to_vec(),
            note: "a minted preview capability for a PDF, redeemable more than once inside \
                   its window; `kind` is a closed set of one and any other is refused; possession \
                   inside the expiry window is the whole defence on that route",
            exemplars: vec![(
                "pdf",
                body_of(PreviewReady {
                    model_id: "tunel-a1b2".into(),
                    native: None,
                    token: "6f1c2d3e4f5a6b7c".into(),
                    kind: "pdf".into(),
                    nonce: Some("n1".into()),
                }),
            )],
            probe: payload_probe::<PreviewReady>(),
            // A body an earlier server sent when a preview could also be a
            // page, which both parsers now refuse. It is structural rather
            // than an exemplar, because an exemplar is a body the writer
            // builds and mutants are derived from it, while this whole body is
            // the fault.
            structural: vec![(
                "kind_html",
                Input::json(body_of(PreviewReady {
                    model_id: "tunel-a1b2".into(),
                    native: None,
                    token: "6f1c2d3e4f5a6b7c".into(),
                    kind: "html".into(),
                    nonce: Some("n1".into()),
                })),
            )],
        },
        ShapeSpec {
            name: "app_ready",
            kinds: AppReady::KINDS.to_vec(),
            note: "a resident's app is open and the phone may frame its origin; `started` says \
                   whether this open started the process, so the frame must load afresh",
            exemplars: vec![
                (
                    "started",
                    body_of(AppReady {
                        model_id: "tunel-a1b2".into(),
                        path: "site".into(),
                        name: "Notes".into(),
                        origin: "https://10.7.0.1:8601".into(),
                        started: true,
                        manifest: Some(true),
                        nonce: Some("n1".into()),
                    }),
                ),
                (
                    "reopened",
                    body_of(AppReady {
                        model_id: "tunel-a1b2".into(),
                        path: "site".into(),
                        name: "Notes".into(),
                        origin: "https://10.7.0.1:8601".into(),
                        started: false,
                        manifest: Some(false),
                        nonce: None,
                    }),
                ),
                (
                    "from an older control plane",
                    body_of(AppReady {
                        model_id: "tunel-a1b2".into(),
                        path: "site".into(),
                        name: "Notes".into(),
                        origin: "https://10.7.0.1:8601".into(),
                        started: true,
                        manifest: None,
                        nonce: None,
                    }),
                ),
            ],
            probe: payload_probe::<AppReady>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "app_refused",
            kinds: AppRefused::KINDS.to_vec(),
            note: "an app did not open; one exemplar per word of the closed `AppRefusal` \
                   vocabulary, because the phone draws each through a sentence table of its \
                   own; `detail` rides a bad manifest, and a start the server's sandbox \
                   refused, where it is the sentence to show",
            exemplars: AppRefusal::ALL
                .iter()
                .map(|reason| {
                    let detail = (*reason == AppRefusal::BadManifest)
                        .then(|| "command must not be empty".to_string());
                    (
                        reason.as_wire(),
                        body_of(AppRefused {
                            model_id: "tunel-a1b2".into(),
                            path: "site".into(),
                            reason: *reason,
                            detail,
                            nonce: Some("n1".into()),
                        }),
                    )
                })
                .chain(std::iter::once((
                    "start-failed-sandbox",
                    body_of(AppRefused {
                        model_id: "tunel-a1b2".into(),
                        path: "site".into(),
                        reason: AppRefusal::StartFailed,
                        detail: Some(
                            "The sandbox on the server is missing or out of date. \
                             Run the installer again at the desk."
                                .into(),
                        ),
                        nonce: Some("n1".into()),
                    }),
                )))
                .collect(),
            probe: payload_probe::<AppRefused>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "device_list",
            kinds: DeviceList::KINDS.to_vec(),
            note: "every phone enrolled on this server, as the phone that asked reads it; each \
                   row says what this server can do about that device and nothing on the phone \
                   can work any of it out",
            // One exemplar carries all three kinds of row, because rows are
            // distinguished by their fields, not by the body they arrive in. A
            // real listing mixes the phone in hand, a phone revocable from the
            // app, and one that must be removed at the desk.
            exemplars: vec![(
                "listing",
                body_of(DeviceList {
                    devices: vec![
                        // The phone in the operator's hand. It is never
                        // offered a revoke control (the control is absent, not
                        // disabled), and no note replaces it, so `note` is an
                        // explicit null.
                        DeviceRow {
                            device_id: "d-1111111111111111".into(),
                            name: "the phone in hand".into(),
                            fingerprint: "1111111111111111".into(),
                            enrolled_at: 1_700_000_000_000,
                            this_one: true,
                            revocable: false,
                            note: None,
                            last_seen_at: 1_700_000_300_000,
                        },
                        // A tunnel address is on record, so the slider on
                        // this row can revoke all of the device's access.
                        DeviceRow {
                            device_id: "d-2222222222222222".into(),
                            name: "the old phone".into(),
                            fingerprint: "2222222222222222".into(),
                            enrolled_at: 1_700_000_100_000,
                            this_one: false,
                            revocable: true,
                            note: None,
                            last_seen_at: 1_700_000_300_000,
                        },
                        // Enrolled before addresses were recorded, so none of
                        // its peers has been positively removed, and it must
                        // be removed at the desk. The row carries its own
                        // sentence.
                        DeviceRow {
                            device_id: "d-3333333333333333".into(),
                            name: "august".into(),
                            fingerprint: "3333333333333333".into(),
                            enrolled_at: 1_700_000_200_000,
                            this_one: false,
                            revocable: false,
                            note: Some(
                                "remove at the desk: tunneld revoke 3333333333333333".into(),
                            ),
                            // Not connected since `last_seen_at` was added.
                            last_seen_at: 0,
                        },
                    ],
                }),
            )],
            probe: payload_probe::<DeviceList>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "rename_refused",
            kinds: RenameRefused::KINDS.to_vec(),
            note: "why a rename was turned away, sent to the asking device alone",
            exemplars: RenameRefusal::ALL
                .iter()
                .map(|r| (r.as_wire(), body_of(RenameRefused { reason: *r })))
                .collect(),
            probe: payload_probe::<RenameRefused>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "request_refused",
            kinds: RequestRefused::KINDS.to_vec(),
            note: "a command the control plane could not carry out and had no answer of its own \
                   kind for, sent to the asking device alone; the phone ends whichever request \
                   holds the nonce with that request's own deadline outcome, and no reason \
                   travels",
            exemplars: vec![(
                "busy_preview",
                body_of(RequestRefused {
                    command: "preview".into(),
                    nonce: "n1".into(),
                }),
            )],
            probe: payload_probe::<RequestRefused>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "revoke_ack",
            kinds: RevokeAck::KINDS.to_vec(),
            note: "the answer to the one irreversible thing a phone can do to another phone; \
                   always sent, always carrying the nonce the device signed",
            exemplars: vec![
                (
                    "removed",
                    body_of(RevokeAck {
                        nonce: "n1".into(),
                        device_id: "d-2222222222222222".into(),
                        ok: true,
                        // Serialized as an explicit null rather than omitted:
                        // there is no reason to give, and the field is still
                        // part of the shape.
                        reason: None,
                    }),
                ),
                (
                    "refused",
                    body_of(RevokeAck {
                        nonce: "n2".into(),
                        device_id: "d-3333333333333333".into(),
                        ok: false,
                        // A closed word from this server's `tunneld::revoke`.
                        reason: Some("registry".into()),
                    }),
                ),
                (
                    "helper_said",
                    body_of(RevokeAck {
                        nonce: "n3".into(),
                        device_id: "d-2222222222222222".into(),
                        ok: false,
                        // The root helper's word, carried verbatim rather than
                        // translated into this server's vocabulary, because the
                        // helper's refusals concern the tunnel and this
                        // server's concern itself. It is a literal because this
                        // crate does not depend on the helper.
                        reason: Some("wg-failed".into()),
                    }),
                ),
                (
                    "identity_not_removed",
                    body_of(RevokeAck {
                        nonce: "n4".into(),
                        device_id: "d-2222222222222222".into(),
                        ok: false,
                        // The device is removed from the tunnel but its record
                        // remains on the server. This must never be reported as
                        // success.
                        reason: Some("identity-not-removed".into()),
                    }),
                ),
            ],
            probe: payload_probe::<RevokeAck>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "usage_limits",
            kinds: UsageLimitsBody::KINDS.to_vec(),
            note: "how much of each harness's usage limits the account has used, answered to the \
                   one device that asked and never stored; a window absent is one the harness did \
                   not report, and a harness with no number carries the sentence saying why",
            exemplars: vec![
                // Both harnesses report numbers, in the shape the
                // non-spending probe measured: Claude Code reports a weekly
                // and a 5-hour window, and Codex on that plan reports only the
                // weekly one.
                (
                    "both",
                    body_of(UsageLimitsBody {
                        claude_code: HarnessLimits {
                            weekly: Some(Window {
                                pct: 86,
                                resets_at_ms: 1_792_602_799_556,
                            }),
                            five_hour: Some(Window {
                                pct: 60,
                                resets_at_ms: 1_792_516_799_556,
                            }),
                            error: None,
                            checked_at_ms: 1_792_500_000_000,
                        },
                        codex: HarnessLimits {
                            weekly: Some(Window {
                                pct: 4,
                                resets_at_ms: 1_793_350_000_000,
                            }),
                            five_hour: None,
                            error: None,
                            checked_at_ms: 1_792_500_000_100,
                        },
                    }),
                ),
                // A harness that gave no number has no window and carries the
                // sentence the operator reads instead, never a stale number.
                (
                    "one_failed",
                    body_of(UsageLimitsBody {
                        claude_code: HarnessLimits {
                            weekly: Some(Window {
                                pct: 86,
                                resets_at_ms: 1_792_602_799_556,
                            }),
                            five_hour: None,
                            error: None,
                            checked_at_ms: 1_792_500_000_000,
                        },
                        codex: HarnessLimits {
                            weekly: None,
                            five_hour: None,
                            error: Some("Codex isn't installed.".into()),
                            checked_at_ms: 1_792_500_000_100,
                        },
                    }),
                ),
                // The other way round, so each harness's error and five-hour
                // window is set in at least one exemplar.
                (
                    "other_failed",
                    body_of(UsageLimitsBody {
                        claude_code: HarnessLimits {
                            weekly: None,
                            five_hour: None,
                            error: Some("Claude Code isn't signed in.".into()),
                            checked_at_ms: 1_792_500_000_000,
                        },
                        codex: HarnessLimits {
                            weekly: Some(Window {
                                pct: 4,
                                resets_at_ms: 1_793_350_000_000,
                            }),
                            five_hour: Some(Window {
                                pct: 12,
                                resets_at_ms: 1_792_516_000_000,
                            }),
                            error: None,
                            checked_at_ms: 1_792_500_000_100,
                        },
                    }),
                ),
            ],
            probe: payload_probe::<UsageLimitsBody>(),
            structural: vec![],
        },
    ]
}

/// The instant every signed exemplar claims to have been signed at.
///
/// A fixed literal rather than the clock, because these files are checked in
/// and a clock value would rewrite every vector on every run. It is non-zero
/// because zero is what an app built before `issued_at` sends, and an
/// exemplar is what a current writer emits.
const EXEMPLAR_ISSUED_AT: u64 = 1_757_000_000_000;

fn signed(action: &SignedAction) -> Value {
    serde_json::to_value(action).expect("an action is plain JSON data")
}

fn action_shapes() -> Vec<ShapeSpec> {
    vec![
        ShapeSpec {
            name: "dictate_begin",
            kinds: vec![],
            note: "admit one bounded dictation upload; request_id correlates the asking phone only",
            exemplars: vec![("begin", signed(&SignedAction::DictateBegin(DictateBegin {
                model_id: "tunel-a1b2".into(),
                request_id: "dictation-1".into(),
                left_context: "Before ".into(),
                right_context: " after".into(),
                nonce: "dictation-nonce-1".into(),
                issued_at: EXEMPLAR_ISSUED_AT,
            })))],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "cancel_native",
            kinds: vec![],
            note: "cooperatively cancel one fenced native run through its measured route",
            exemplars: vec![(
                "cancel",
                signed(&SignedAction::CancelNative(CancelNative {
                    model_id: "native-0123456789abcdef".into(),
                    native_generation: 4,
                    issued_at: EXEMPLAR_ISSUED_AT,
                    nonce: "n-cancel".into(),
                })),
            )],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "stop",
            kinds: vec![],
            note: "stop a resident; an absent mode is the stronger stop",
            exemplars: vec![(
                "stop",
                signed(&SignedAction::Stop(Stop {
                    model_id: "tunel-a1b2".into(),
                    mode: StopMode::Stop,
                    nonce: "n1".into(),
                    issued_at: EXEMPLAR_ISSUED_AT,
                })),
            )],
            probe: Box::new(action_probe),
            structural: vec![
                (
                    // Reading signed bytes through a value keeps the last of
                    // two identical keys and discards the first, so two
                    // different targets under one signature would resolve to
                    // one of them without an error.
                    "duplicate_key",
                    Input::text(
                        r#"{"action":"stop","model_id":"tunel-a1b2","model_id":"tunel-c3d4","nonce":"n1"}"#,
                    ),
                ),
                (
                    // Refused rather than treated as the stronger stop. The
                    // server cannot honour a mode it does not have, and
                    // killing the resident outright is not a safe
                    // interpretation of that request.
                    "unknown_mode",
                    Input::text(
                        r#"{"action":"stop","model_id":"tunel-a1b2","mode":"pause","nonce":"n1"}"#,
                    ),
                ),
            ],
        },
        ShapeSpec {
            name: "approval_response",
            kinds: vec![],
            note: "answer an approval the resident is waiting on",
            exemplars: vec![
                (
                    "decision",
                    signed(&SignedAction::ApprovalResponse(ApprovalResponse {
                        model_id: "tunel-a1b2".into(),
                        request_id: "r1".into(),
                        target_kind: ApprovalTargetKind::HarnessPermission,
                        decision: "decline".into(),
                        reply: None,
                        note: None,
                        suggestion: None,
                        nonce: "n1".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
                (
                    "answer",
                    signed(&SignedAction::ApprovalResponse(ApprovalResponse {
                        model_id: "tunel-a1b2".into(),
                        request_id: "r1".into(),
                        target_kind: ApprovalTargetKind::HarnessPermission,
                        decision: "answer".into(),
                        reply: Some("the second one".into()),
                        note: None,
                        // Kept as unparsed JSON. The control plane forwards it
                        // only when it equals an offer the request itself
                        // made, and that comparison needs the exact shape sent.
                        suggestion: Some(json!({"type": "rule", "rule": "Bash(ls:*)"})),
                        nonce: "n1".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
                (
                    // A card with several questions, answered with the tapped
                    // labels and a note about the whole card. The note has its
                    // own field because the adapters split `reply` at `", "`
                    // to match each tapped label to its question. A sentence
                    // in `reply` would be split at its commas, and a fragment
                    // equal to an option's label would become a choice nobody
                    // made.
                    "answer_with_a_note",
                    signed(&SignedAction::ApprovalResponse(ApprovalResponse {
                        model_id: "tunel-a1b2".into(),
                        request_id: "r1".into(),
                        target_kind: ApprovalTargetKind::HarnessPermission,
                        decision: "answer".into(),
                        reply: Some("Postgres, Later".into()),
                        note: Some("after the freeze, not before".into()),
                        suggestion: None,
                        nonce: "n1".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
            ],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "launch",
            kinds: vec![],
            note: "start a resident in a directory",
            exemplars: vec![
                (
                    "launch",
                    signed(&SignedAction::Launch(Launch {
                        path: "/srv/work/a".into(),
                        create: false,
                        harness: Harness::ClaudeCode,
                        name: None,
                        provider: None,
                        harness_model: None,
                        coordinator: false,
                        can_spawn: false,
                        nonce: "n1".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
                (
                    "named_with_capabilities",
                    signed(&SignedAction::Launch(Launch {
                        path: "/srv/work/a".into(),
                        create: false,
                        harness: Harness::ClaudeCode,
                        name: Some("Coordinator".into()),
                        provider: None,
                        harness_model: None,
                        coordinator: true,
                        can_spawn: true,
                        nonce: "n2".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
                (
                    "codex_on_ollama",
                    signed(&SignedAction::Launch(Launch {
                        path: "/srv/work/a".into(),
                        create: false,
                        harness: Harness::Codex,
                        name: None,
                        provider: Some("ollama".into()),
                        harness_model: Some("qwen3:0.6b".into()),
                        coordinator: false,
                        can_spawn: false,
                        nonce: "n3".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
            ],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "resume",
            kinds: vec![],
            note: "bring a stopped session back on its own transcript",
            exemplars: vec![
                (
                    "resume",
                    signed(&SignedAction::Resume(Resume {
                        model_id: "tunel-a1b2".into(),
                        prompt: None,
                        nonce: "n1".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
                (
                    "prompted",
                    signed(&SignedAction::Resume(Resume {
                        model_id: "tunel-a1b2".into(),
                        prompt: Some("carry on".into()),
                        nonce: "n1".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
            ],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "forget",
            kinds: vec![],
            note: "remove a session and its trace, irreversibly",
            exemplars: vec![(
                "forget",
                signed(&SignedAction::Forget(Forget {
                    model_id: "tunel-a1b2".into(),
                    nonce: "n1".into(),
                    issued_at: EXEMPLAR_ISSUED_AT,
                })),
            )],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "forget_many",
            kinds: vec![],
            note: "remove several residents and their traces, irreversibly",
            exemplars: vec![(
                "request",
                signed(&SignedAction::ForgetMany(ForgetMany {
                    model_ids: vec!["tunel-a1b2".into(), "tunel-c3d4".into()],
                    nonce: "n1".into(),
                    issued_at: EXEMPLAR_ISSUED_AT,
                })),
            )],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "deploy",
            kinds: vec![],
            note: "approve a staged deploy; the wire word is \"deploy\", not \"deploy_response\" \
                   — the frame kind that carries this action and the action word inside it \
                   deliberately differ, matching crates/tunel-updated/src/verify.rs's DEPLOY_ACTION \
                   check, which this crate does not depend on and cannot import a constant from",
            exemplars: vec![(
                "deploy",
                signed(&SignedAction::Deploy(Deploy {
                    request_id: "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6".into(),
                    bundle_sha256: "b".repeat(64),
                    serial: 3,
                    deploy_sig: "c2lnbmF0dXJlLWJ5dGVzLXBsYWNlaG9sZGVyLTY0Ynl0ZXMtbG9uZy1wYWRkZWQtb3V0IQ=="
                        .into(),
                    nonce: "n1".into(),
                    issued_at: EXEMPLAR_ISSUED_AT,
                })),
            )],
            probe: Box::new(action_probe),
            structural: vec![(
                // The property `stop`'s duplicate_key case pins: reading
                // signed bytes through a value keeps the last of two identical
                // keys and discards the first, which for a deploy approval
                // would let a claimed hash or serial be replaced in transit
                // without an error. The inner signature over
                // `deploy_inner_string` binds the approval to one staged build.
                // This outer case checks that `SignedAction::from_payload_str`
                // refuses duplicate keys here as for every other signed action.
                "duplicate_key",
                Input::text(
                    r#"{"action":"deploy","request_id":"r1","request_id":"r2","bundle_sha256":"c","serial":3,"deploy_sig":"sig","nonce":"n1"}"#,
                ),
            )],
        },
        ShapeSpec {
            name: "deploy_enroll",
            kinds: vec![],
            note: "register this device's deploy-signing public key",
            exemplars: vec![(
                "deploy_enroll",
                signed(&SignedAction::DeployEnroll(DeployEnroll {
                    deploy_pub: "deploy-pub-key-bytes".into(),
                    nonce: "n1".into(),
                    issued_at: EXEMPLAR_ISSUED_AT,
                })),
            )],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "preview",
            kinds: vec![],
            note: "mint a viewer URL for a file in a resident's working directory; the URL is a \
                   bearer credential, which is why this is signed at all, and `nonce` is optional \
                   here alone — a preview mints rather than acknowledging, so there is no \
                   in-flight request to correlate with",
            exemplars: vec![
                (
                    "preview",
                    signed(&SignedAction::Preview(Preview {
                        model_id: "tunel-a1b2".into(),
                        path: "docs/report.html".into(),
                        nonce: None,
                        issued_at: EXEMPLAR_ISSUED_AT,
                        scripts: false,
                    })),
                ),
                (
                    "correlated",
                    signed(&SignedAction::Preview(Preview {
                        model_id: "tunel-a1b2".into(),
                        path: "docs/report.html".into(),
                        nonce: Some("n1".into()),
                        issued_at: EXEMPLAR_ISSUED_AT,
                        scripts: false,
                    })),
                ),
            ],
            probe: Box::new(action_probe),
            structural: vec![(
                // `stop`'s duplicate_key case, for the one action that mints a
                // bearer capability: two paths under one signature would
                // resolve to the last without an error, and the returned URL
                // would name a file the operator never signed for.
                "duplicate_key",
                Input::text(
                    r#"{"action":"preview","model_id":"tunel-a1b2","path":"a.html","path":"b.html"}"#,
                ),
            )],
        },
        ShapeSpec {
            name: "open_app",
            kinds: vec![],
            note: "start a resident's app and relay a port to it; signed because it starts a \
                   process with write authority over a folder, so the nonce is required and \
                   refused empty. `screen` is the phone's app-screen id, reused by every \
                   automatic reopen of that screen",
            exemplars: vec![(
                "open",
                signed(&SignedAction::OpenApp(OpenApp {
                    model_id: "tunel-a1b2".into(),
                    path: "site".into(),
                    screen: "0123456789abcdef0123456789abcdef".into(),
                    nonce: Some("n1".into()),
                    issued_at: EXEMPLAR_ISSUED_AT,
                })),
            )],
            probe: Box::new(action_probe),
            structural: vec![(
                "duplicate_key",
                Input::text(
                    r#"{"action":"open_app","model_id":"tunel-a1b2","path":"a","path":"b","screen":"s","nonce":"n1","issued_at":1}"#,
                ),
            )],
        },
        ShapeSpec {
            name: "root_response",
            kinds: vec![],
            note: "the phone's answer to a root request; signed because an approval makes the \
                   updater run a command as root. `root_sig` is the inner signature under the \
                   deploy key and rides an approval only. The nonce is required and refused \
                   empty",
            exemplars: vec![
                (
                    "approve",
                    signed(&SignedAction::RootResponse(RootResponse {
                        request_id: "rr-a1b2c3".into(),
                        decision: RootDecision::Approve,
                        root_sig: Some("ab".repeat(64)),
                        nonce: "n1".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
                (
                    "decline",
                    signed(&SignedAction::RootResponse(RootResponse {
                        request_id: "rr-a1b2c3".into(),
                        decision: RootDecision::Decline,
                        root_sig: None,
                        nonce: "n2".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
            ],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "usage_limits",
            kinds: vec![],
            note: "ask how much of each harness's usage limits the account has used; it names \
                   nothing, and is signed because answering it starts harness processes, so the \
                   nonce is required and refused empty — an empty one would make it replayable",
            exemplars: vec![(
                "check",
                signed(&SignedAction::UsageLimits(UsageLimits {
                    nonce: "n1".into(),
                    issued_at: EXEMPLAR_ISSUED_AT,
                })),
            )],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "launch_models",
            kinds: vec![],
            note: "ask which models one harness row offers at launch; signed because answering \
                   the Codex row starts a harness process, so the nonce is required and refused \
                   empty",
            exemplars: vec![
                (
                    "claude",
                    signed(&SignedAction::LaunchModels(LaunchModels {
                        harness: Harness::ClaudeCode,
                        provider: None,
                        nonce: "n1".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
                (
                    "codex",
                    signed(&SignedAction::LaunchModels(LaunchModels {
                        harness: Harness::Codex,
                        provider: None,
                        nonce: "n2".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
                (
                    "ollama",
                    signed(&SignedAction::LaunchModels(LaunchModels {
                        harness: Harness::Codex,
                        provider: Some("ollama".into()),
                        nonce: "n3".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
            ],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "write_file",
            kinds: vec![],
            note: "one part of a whole-file save into a resident's working directory; signed \
                   because it changes a file the operator owns, so every field comes from inside \
                   the signature and the nonce is required and refused empty; the part must be \
                   below the part count, the upload id 1 to 64 lower-case hex characters and the \
                   base hash 64",
            exemplars: vec![
                (
                    "first_of_three",
                    signed(&SignedAction::WriteFile(WriteFile {
                        model_id: "tunel-a1b2".into(),
                        path: "src/main.rs".into(),
                        upload_id: "0123456789abcdef0123456789abcdef".into(),
                        part: 0,
                        parts: 3,
                        base_sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
                            .into(),
                        text: "fn main() {\r\n".into(),
                        nonce: "n1".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
                (
                    "an_empty_file",
                    signed(&SignedAction::WriteFile(WriteFile {
                        model_id: "tunel-a1b2".into(),
                        path: "notes.md".into(),
                        upload_id: "ab".into(),
                        part: 0,
                        parts: 1,
                        base_sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
                            .into(),
                        text: String::new(),
                        nonce: "n2".into(),
                        issued_at: EXEMPLAR_ISSUED_AT,
                    })),
                ),
            ],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "compact",
            kinds: vec![],
            note: "ask a resident's harness to summarise its conversation and carry on from the \
                   summary; signed because it irreversibly changes the session's working memory",
            exemplars: vec![(
                "compact",
                signed(&SignedAction::Compact(Compact {
                    model_id: "tunel-a1b2".into(),
                    nonce: "n1".into(),
                    issued_at: EXEMPLAR_ISSUED_AT,
                })),
            )],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "set_harness_model",
            kinds: vec![],
            note: "change which model a resident's harness runs from now on; `model_id` is the \
                   resident and `harness_model` the AI model, in the harness's own words",
            exemplars: vec![(
                "set_harness_model",
                signed(&SignedAction::SetHarnessModel(SetHarnessModel {
                    model_id: "tunel-a1b2".into(),
                    harness_model: "sonnet".into(),
                    nonce: "n1".into(),
                    issued_at: EXEMPLAR_ISSUED_AT,
                })),
            )],
            probe: Box::new(action_probe),
            structural: vec![],
        },
        ShapeSpec {
            name: "revoke_device",
            kinds: vec![],
            note: "take an enrolled device's access away; the signature is the requester's and \
                   `device_id` names the target, inside the signature so it cannot be re-aimed",
            exemplars: vec![(
                "revoke_device",
                signed(&SignedAction::RevokeDevice(RevokeDevice {
                    device_id: "dev-other-1".into(),
                    nonce: "n1".into(),
                    issued_at: EXEMPLAR_ISSUED_AT,
                })),
            )],
            probe: Box::new(action_probe),
            structural: vec![],
        },
    ]
}

/// Faults of the signed bytes themselves, which belong to no single action.
fn action_structurals() -> Vec<(&'static str, Input)> {
    vec![
        ("not_an_object", Input::text("\"stop\"")),
        ("null", Input::text("null")),
        ("empty", Input::text("")),
        ("truncated", Input::text("{")),
        (
            "unknown_action",
            Input::text(r#"{"action":"reboot","nonce":"n1"}"#),
        ),
        (
            "no_action",
            Input::text(r#"{"model_id":"m1","nonce":"n1"}"#),
        ),
    ]
}

fn frame_value(frame: &Frame) -> Value {
    serde_json::to_value(frame).expect("a frame is plain JSON data")
}

fn envelope_shapes() -> Vec<ShapeSpec> {
    vec![ShapeSpec {
        name: "frame",
        kinds: vec![],
        note: "the envelope every channel carries; its body stays untyped, and the per-kind \
               shapes are read above rejoin",
        exemplars: vec![
            (
                "record",
                frame_value(&Frame {
                    v: PROTO_V,
                    channel: "control".into(),
                    model_id: None,
                    seq: 42,
                    ts: 1_700_000_000_000,
                    kind: "heartbeat".into(),
                    content_type: "application/json".into(),
                    body: Some(json!({ "t": 1_700_000_000_000u64 })),
                    blob_ref: None,
                    part: None,
                    parts: None,
                }),
            ),
            (
                "piece",
                // One piece of a split record. The pieces share the record's
                // sequence number and are distinguished by `part`, so a reader
                // walking history tracks `(seq, part)` rather than `seq`.
                frame_value(&Frame {
                    v: PROTO_V,
                    channel: "trace/tunel-a1b2".into(),
                    model_id: Some("tunel-a1b2".into()),
                    seq: 42,
                    ts: 1_700_000_000_000,
                    kind: "trace".into(),
                    content_type: "application/json".into(),
                    body: Some(json!({ "chunk": "{\"type\":\"assistant\"" })),
                    blob_ref: None,
                    part: Some(0),
                    parts: Some(2),
                }),
            ),
        ],
        probe: Box::new(frame_probe),
        structural: vec![(
            // The greeting refuses a stale client. The envelope's version
            // check is a second refusal beneath it.
            "version_too_new",
            Input::json(json!({
                "v": PROTO_V + 1,
                "channel": "control",
                "seq": 42,
                "ts": 1_700_000_000_000u64,
                "type": "heartbeat",
                "content_type": "application/json",
            })),
        )],
    }]
}

// ---------------------------------------- where the client is not as strict

/// The places where the **client's** reader is deliberately more lenient than
/// this crate's writer, so that a case refused here must be accepted by
/// TypeScript.
///
/// No Rust test can measure this table, and it lists only fields where the
/// leniency is a decision with a reason rather than an oversight. The
/// TypeScript suite reading these files checks each entry, so a wrong entry
/// makes that suite fail.
struct Leniency {
    shape: &'static str,
    /// Where the leniency applies, in one of three forms: a JSON pointer into
    /// the shape, a pointer ending in [`PATH_PREFIX`] for that pointer and
    /// everything below it, or `*` for the whole shape.
    ///
    /// The prefix form exists because the derivation creates a case per
    /// member of every array, so an exemplar with three rows of seven fields
    /// derives dozens of paths for the same decision. A table with a line per
    /// path is too long to read and hides gaps. The prefix states what the
    /// leniency covers: anything inside a row, not one particular field.
    path: &'static str,
    why: &'static str,
}

/// The suffix that turns a pointer into "this and everything below it".
///
/// A pointer cannot contain an unescaped `/` inside a token (`escape` writes
/// `~1` for one), so a path ending in `/*` is always the prefix form, never a
/// member named `*`.
const PATH_PREFIX: &str = "/*";

/// `*` is the whole shape and matches every case of it, including cases with
/// no path. A prefix covers everything below the pointer it names, so
/// `/devices/*` covers `/devices/0` and `/devices/0/name` but not `/devices`
/// itself, the field that is the whole payload, which both sides refuse.
fn path_covers(entry: &str, path: Option<&str>) -> bool {
    if entry == "*" {
        return true;
    }
    let Some(path) = path else {
        return false;
    };
    match entry.strip_suffix(PATH_PREFIX) {
        Some(prefix) => path.starts_with(&format!("{prefix}/")),
        None => entry == path,
    }
}

const CLIENT_DOES_NOT_READ: &[Leniency] = &[
    Leniency {
        shape: "heartbeat",
        path: "*",
        why: "what proves the kill switch is still there is that the frame arrived, not what it \
              said; a reader that refused a beat would take the \"kill switch may be down\" \
              warning down with it and nothing would go red",
    },
    Leniency {
        shape: "chat_ack",
        path: "/delivered",
        why: "the client's parseAck carries the correlation and the result, and does not read \
              the delivery flag at all",
    },
    Leniency {
        shape: "chat_ack",
        path: "/reason",
        why: "same parser: a chat ack's reason is read where the send is remembered, not at the \
              body check",
    },
    Leniency {
        shape: "launch_ack",
        path: "/reason",
        why: "a launch ack is read by the shared parseAck, which names only the fields every ack \
              has",
    },
    // Declared once for everything inside a row rather than per field,
    // because the decision concerns the row, not any one of its fields.
    Leniency {
        shape: "device_list",
        path: "/devices/*",
        why: "the client drops a row it cannot read and still draws the rest of the listing, \
              because a device missing from a listing is one the operator can still act on at \
              the desk while a listing that vanished tells them nothing at all; this crate is \
              the writer and refuses a row it would not have written. The list itself is not \
              covered: both sides refuse a body with no devices array",
    },
];

/// The leniency table as written into a file, with the sides named. A suite
/// that only the `rust` side checks gets no entries, so it cannot claim a
/// disagreement.
fn asymmetries_for(
    sides: &[&'static str],
    shapes: &BTreeMap<&'static str, ShapeInfo>,
) -> Vec<Asymmetry> {
    if !sides.contains(&"ts") {
        return vec![];
    }
    CLIENT_DOES_NOT_READ
        .iter()
        .filter(|a| shapes.contains_key(a.shape))
        .map(|a| Asymmetry {
            shape: a.shape,
            path: a.path,
            rejected_by: vec!["rust"],
            accepted_by: vec!["ts"],
            why: a.why,
        })
        .collect()
}

/// Whether the client reads this field at all. The client cannot refuse a
/// field it does not read, whatever this crate does with the same bytes.
fn client_reads(shape: &str, path: Option<&str>) -> bool {
    !CLIENT_DOES_NOT_READ
        .iter()
        .any(|a| a.shape == shape && path_covers(a.path, path))
}

// ----------------------------------------------------------- the derivation

/// Keeps a case unless an earlier exemplar of the same shape already produced
/// the same artefact. Two exemplars that differ in one field derive the same
/// mutant of another field, and the file holds one case per artefact.
fn push(case: Case, seen: &mut BTreeSet<String>, cases: &mut Vec<Case>) {
    if seen.insert(case.input.key()) {
        cases.push(case);
    }
}

struct SuiteSpec {
    suite: &'static str,
    surface: &'static str,
    subject: &'static str,
    signed: bool,
    unknown_fields: &'static str,
    sides: Vec<&'static str>,
    shapes: Vec<ShapeSpec>,
    /// Faults of the artefact itself that belong to no shape.
    structural: Vec<(&'static str, Input)>,
    probe: Option<Probe>,
}

fn build(spec: SuiteSpec) -> Suite {
    let mut cases: Vec<Case> = vec![];
    let mut shapes = BTreeMap::new();

    for shape in &spec.shapes {
        shapes.insert(
            shape.name,
            ShapeInfo {
                kinds: shape.kinds.clone(),
                note: shape.note,
            },
        );
        let mut seen: BTreeSet<String> = BTreeSet::new();
        // Every exemplar first, then every mutant. A shape can carry two
        // exemplars where one is the other with a field nulled (a resident that
        // ended with no exit code is one), and the mutant is the one dropped as
        // a duplicate, so a shape the writer builds is never recorded as a
        // fault.
        for (exemplar, value) in &shape.exemplars {
            push(
                verdict_case(
                    format!("{}.{}", shape.name, exemplar),
                    shape,
                    None,
                    None,
                    Some(shape.note),
                    artefact(spec.subject, value.clone()),
                    &spec.sides,
                    None,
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
                // An empty string is a wrong value, not a wrong type, and the
                // two are different faults. An empty token matches either
                // nothing or everything, depending on how a reader looks it up.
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
                            artefact(spec.subject, mutated),
                            &spec.sides,
                            Some(pointer.as_str()),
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
                        artefact(spec.subject, with_surplus(value, object, SURPLUS_FIELD)),
                        &spec.sides,
                        None,
                    ),
                    &mut seen,
                    &mut cases,
                );
            }
        }

        // Every shape is tested with input that is not an object, derived
        // here rather than listed per shape, because every parser must handle
        // this fault and it is easy to leave out of a hand-written list.
        if spec.subject == "json" && !shape.exemplars.is_empty() {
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
                    Input::json(json!("not-an-object")),
                    &spec.sides,
                    None,
                ),
                &mut seen,
                &mut cases,
            );
        }

        for (what, input) in &shape.structural {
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
                    input.clone(),
                    &spec.sides,
                    None,
                ),
                &mut seen,
                &mut cases,
            );
        }
    }

    if let Some(probe) = &spec.probe {
        for (what, input) in &spec.structural {
            let mut verdict = BTreeMap::new();
            let outcome = match probe(input) {
                None => ACCEPT,
                Some(fault) => reject(fault),
            };
            for side in &spec.sides {
                verdict.insert(
                    *side,
                    Verdict {
                        outcome: outcome.outcome,
                        fault: if *side == "rust" { outcome.fault } else { None },
                    },
                );
            }
            cases.push(Case {
                id: format!("any.structural.{what}"),
                shape: "*",
                from: None,
                mutation: Some(Mutation {
                    op: "structural",
                    path: None,
                    what: Some(what),
                }),
                note: None,
                input: input.clone(),
                verdict,
            });
        }
    }

    Suite {
        format: FORMAT,
        suite: spec.suite,
        generator: GENERATOR,
        surface: spec.surface,
        subject: spec.subject,
        signed: spec.signed,
        unknown_fields: spec.unknown_fields,
        asymmetries: asymmetries_for(&spec.sides, &shapes),
        sides: spec.sides,
        shapes,
        cases,
    }
}

fn artefact(subject: &str, value: Value) -> Input {
    match subject {
        "json" => Input::json(value),
        // A signature covers the signed bytes, so a case carries them as bytes
        // and a reader must not substitute a re-serialized value.
        "text" => Input::text(serde_json::to_string(&value).expect("a value serializes")),
        other => unreachable!("unknown subject {other}"),
    }
}

#[allow(clippy::too_many_arguments)]
fn verdict_case(
    id: String,
    shape: &ShapeSpec,
    from: Option<String>,
    mutation: Option<Mutation>,
    note: Option<&'static str>,
    input: Input,
    sides: &[&'static str],
    path: Option<&str>,
) -> Case {
    let measured = (shape.probe)(&input);
    let mut verdict = BTreeMap::new();
    for side in sides {
        let outcome = match (measured, *side) {
            (None, _) => ACCEPT,
            // The client's deliberate leniency: a field it does not read
            // cannot make it refuse a body.
            (Some(_), "ts") if !client_reads(shape.name, path) => ACCEPT,
            (Some(fault), "rust") => reject(fault),
            (Some(_), _) => Verdict {
                outcome: "reject",
                fault: None,
            },
        };
        verdict.insert(*side, outcome);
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

/// Bodies the device sends that no signature covers. This crate is the
/// reader, and the phone is the writer, with no reader of its own to check
/// against these vectors.
fn device_payload_shapes() -> Vec<ShapeSpec> {
    vec![
        ShapeSpec {
            name: "resolve_paths",
            kinds: vec![RESOLVE_PATHS],
            note: "a device asking which strings in a resident's messages name a file: \
               unsigned, a read like `read`, answered to the asking device alone; bounded so \
               the request and its answer each fit one frame",
            exemplars: vec![(
                "ask",
                serde_json::to_value(ResolvePaths {
                    model_id: "tunel-a1b2".into(),
                    nonce: "0a1b2c3d4e5f6071".into(),
                    candidates: vec![
                        "crates/proto/src/payload.rs".into(),
                        "/home/op/work/README.md:12".into(),
                        ".pdf".into(),
                    ],
                })
                .expect("a body is plain JSON data"),
            )],
            probe: Box::new(|input| {
                let body = input.json.as_ref().expect("a body case carries json");
                match ResolvePaths::from_body(body) {
                    Ok(_) => None,
                    Err(err) => Some(payload_fault(&err)),
                }
            }),
            structural: vec![
                (
                    "too_many_candidates",
                    Input::json(json!({
                        "model_id": "tunel-a1b2",
                        "nonce": "0a1b2c3d4e5f6071",
                        "candidates": vec!["a.md"; MAX_RESOLVE_CANDIDATES + 1],
                    })),
                ),
                (
                    "candidate_too_long",
                    Input::json(json!({
                        "model_id": "tunel-a1b2",
                        "nonce": "0a1b2c3d4e5f6071",
                        "candidates": ["c".repeat(MAX_RESOLVE_CANDIDATE_BYTES + 1)],
                    })),
                ),
                (
                    "nonce_too_wide",
                    Input::json(json!({
                        "model_id": "tunel-a1b2",
                        "nonce": "a".repeat(MAX_NONCE_BYTES + 1),
                        "candidates": ["a.md"],
                    })),
                ),
            ],
        },
        ShapeSpec {
            name: "rename_device",
            kinds: vec![RENAME_DEVICE],
            note: "a device naming itself: unsigned, the device is the session's and never the \
               body's, and the registry trims and bounds the name",
            exemplars: vec![(
                "rename",
                serde_json::to_value(RenameDevice {
                    name: "Kitchen iPad".into(),
                })
                .expect("a body is plain JSON data"),
            )],
            probe: Box::new(|input| {
                let body = input.json.as_ref().expect("a body case carries json");
                match RenameDevice::from_body(body) {
                    Ok(_) => None,
                    Err(err) => Some(payload_fault(&err)),
                }
            }),
            structural: vec![],
        },
        ShapeSpec {
            name: "close_app",
            kinds: vec![CLOSE_APP],
            note: "the phone leaving an app screen: unsigned, since it only takes away what the \
               same device's signed open started, and `screen` keeps a late close of an older \
               screen from stopping a newer one",
            exemplars: vec![(
                "close",
                serde_json::to_value(CloseApp {
                    model_id: "tunel-a1b2".into(),
                    path: "site".into(),
                    screen: "0123456789abcdef0123456789abcdef".into(),
                })
                .expect("a body is plain JSON data"),
            )],
            probe: Box::new(|input| {
                let body = input.json.as_ref().expect("a body case carries json");
                match CloseApp::from_body(body) {
                    Ok(_) => None,
                    Err(err) => Some(payload_fault(&err)),
                }
            }),
            structural: vec![],
        },
    ]
}

// ------------------------------------------------------------- the suites

fn dictation_shapes() -> Vec<ShapeSpec> {
    use DictationFailureReason as Reason;
    use DictationFailureStage as Stage;
    let failures = [
        ("busy", Stage::Admission, Reason::Busy),
        ("unavailable", Stage::Admission, Reason::Unavailable),
        ("expired", Stage::Upload, Reason::Expired),
        ("refused", Stage::Upload, Reason::Refused),
        ("too_large", Stage::Upload, Reason::TooLarge),
        ("timeout", Stage::Final, Reason::Timeout),
        ("no_speech", Stage::Final, Reason::NoSpeech),
        ("interrupted", Stage::Partial, Reason::Interrupted),
    ];
    vec![
        ShapeSpec {
            name: "dictation_ready",
            kinds: DictationReady::KINDS.to_vec(),
            note: "one direct, non-durable upload capability for the asking phone",
            exemplars: vec![(
                "ready",
                body_of(DictationReady {
                    model_id: "tunel-a1b2".into(),
                    request_id: "dictation-1".into(),
                    token: "01".repeat(32),
                }),
            )],
            probe: payload_probe::<DictationReady>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "dictation_partial",
            kinds: DictationPartial::KINDS.to_vec(),
            note: "a provisional hypothesis with a monotonic revision and consumed audio watermark",
            exemplars: vec![(
                "partial",
                body_of(DictationPartial {
                    model_id: "tunel-a1b2".into(),
                    request_id: "dictation-1".into(),
                    revision: 1,
                    text: "spoken words".into(),
                    audio_through_ms: 2_000,
                }),
            )],
            probe: payload_probe::<DictationPartial>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "dictation_final",
            kinds: DictationFinal::KINDS.to_vec(),
            note: "the final hypothesis replaces only the phone's dictated span",
            exemplars: vec![(
                "final",
                body_of(DictationFinal {
                    model_id: "tunel-a1b2".into(),
                    request_id: "dictation-1".into(),
                    revision: 2,
                    text: "Spoken words.".into(),
                }),
            )],
            probe: payload_probe::<DictationFinal>(),
            structural: vec![],
        },
        ShapeSpec {
            name: "dictation_failed",
            kinds: DictationFailed::KINDS.to_vec(),
            note: "a direct failure uses fixed stage/reason words, never backend error text",
            exemplars: failures
                .into_iter()
                .map(|(name, stage, reason)| {
                    (
                        name,
                        body_of(DictationFailed {
                            model_id: "tunel-a1b2".into(),
                            request_id: "dictation-1".into(),
                            stage,
                            reason,
                        }),
                    )
                })
                .collect(),
            probe: payload_probe::<DictationFailed>(),
            structural: vec![],
        },
    ]
}

#[test]
fn dictation_failure_exemplars_cover_every_stage_and_reason() {
    fn stage_word(stage: DictationFailureStage) -> &'static str {
        match stage {
            DictationFailureStage::Admission => "admission",
            DictationFailureStage::Upload => "upload",
            DictationFailureStage::Partial => "partial",
            DictationFailureStage::Final => "final",
        }
    }
    fn reason_word(reason: DictationFailureReason) -> &'static str {
        match reason {
            DictationFailureReason::Busy => "busy",
            DictationFailureReason::Unavailable => "unavailable",
            DictationFailureReason::Expired => "expired",
            DictationFailureReason::Refused => "refused",
            DictationFailureReason::TooLarge => "too_large",
            DictationFailureReason::Timeout => "timeout",
            DictationFailureReason::NoSpeech => "no_speech",
            DictationFailureReason::Interrupted => "interrupted",
        }
    }
    let mut stages = BTreeSet::new();
    let mut reasons = BTreeSet::new();
    for (_, value) in dictation_shapes()
        .into_iter()
        .find(|s| s.name == "dictation_failed")
        .unwrap()
        .exemplars
    {
        let failure = DictationFailed::from_body(&value).unwrap();
        stages.insert(stage_word(failure.stage));
        reasons.insert(reason_word(failure.reason));
    }
    assert_eq!(
        stages,
        BTreeSet::from(["admission", "upload", "partial", "final"])
    );
    assert_eq!(
        reasons,
        BTreeSet::from([
            "busy",
            "unavailable",
            "expired",
            "refused",
            "too_large",
            "timeout",
            "no_speech",
            "interrupted"
        ])
    );
}

fn suites() -> Vec<(&'static str, Suite)> {
    vec![
        (
            "dictation-result.json",
            build(SuiteSpec {
                suite: "proto.dictation-result",
                surface: "direct non-durable dictation results on control at seq zero",
                subject: "json",
                signed: false,
                unknown_fields: "tolerated",
                sides: vec!["rust", "ts"],
                shapes: dictation_shapes(),
                structural: vec![],
                probe: None,
            }),
        ),
        (
            "device-payload.json",
            build(SuiteSpec {
                suite: "proto.device-payload",
                surface: "the unsigned bodies a device sends, read by the server",
                subject: "json",
                signed: false,
                unknown_fields: "tolerated",
                // The phone writes these and has no reader to check. Adding a
                // TypeScript side needs a reader and a regeneration.
                sides: vec!["rust"],
                shapes: device_payload_shapes(),
                structural: vec![],
                probe: None,
            }),
        ),
        (
            "envelope.json",
            build(SuiteSpec {
                suite: "proto.envelope",
                surface: "the frame envelope every channel carries",
                subject: "json",
                signed: false,
                unknown_fields: "tolerated",
                // Only the `rust` side has an envelope reader. The client casts
                // what it parses and validates each body instead, so a `ts`
                // side would accept every case and check nothing.
                sides: vec!["rust"],
                shapes: envelope_shapes(),
                structural: vec![],
                probe: None,
            }),
        ),
        (
            "signed-action.json",
            build(SuiteSpec {
                suite: "proto.signed-action",
                surface: "the eight signed actions, read from the bytes a signature covers",
                subject: "text",
                signed: true,
                // A field the signer wrote and the server ignored changes the
                // meaning of what was signed. This is the only suite in this
                // file that refuses unknown fields.
                unknown_fields: "rejected",
                // The client is the *writer* here and has no reader to check.
                // A TypeScript validator for these would be a new reader, and
                // adding it means adding the side and regenerating.
                sides: vec!["rust"],
                shapes: action_shapes(),
                structural: action_structurals(),
                probe: Some(Box::new(action_probe)),
            }),
        ),
        (
            "server-payload.json",
            build(SuiteSpec {
                suite: "proto.server-payload",
                surface: "the bodies the server sends a device, read above rejoin",
                subject: "json",
                signed: false,
                unknown_fields: "tolerated",
                sides: vec!["rust", "ts"],
                shapes: payload_shapes(),
                structural: vec![],
                probe: None,
            }),
        ),
    ]
}

// --------------------------------------------------------------- the gate

fn vectors_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("vectors")
        .join(OWNED_DIR)
}

fn rendered(suite: &Suite) -> String {
    let mut text = serde_json::to_string_pretty(suite).expect("a suite serializes");
    text.push('\n');
    text
}

/// The drift check.
///
/// A vector file that is never compared becomes a third hand-maintained copy
/// of the protocol. This test makes the checked-in bytes an output of the
/// types rather than a separate document.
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

    // A renamed or removed suite leaves its file behind, and readers would
    // treat that stale file as current.
    let expected: BTreeSet<&str> = built.iter().map(|(name, _)| *name).collect();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".json") && !expected.contains(name.as_str()) {
                drifted.push(format!("{name} is on disk and no generator writes it"));
            }
        }
    }

    assert!(
        drifted.is_empty(),
        "the checked-in vectors no longer match the types:\n  {}\n\
         Regenerate with `TUNEL_UPDATE_VECTORS=1 cargo test -p proto --test vectors`, \
         then read the diff: a change to it is a change to the protocol.",
        drifted.join("\n  "),
    );
}

#[test]
fn listing_reason_words_survive_the_wire_and_older_listings_stay_absent() {
    for reason in [
        "outside",
        "missing",
        "not_a_folder",
        "unreadable",
        "not_set_up",
        "busy",
    ] {
        let body = json!({ "path": "/x", "parent": null, "entries": [], "error": "raw", "reason": reason });
        assert_eq!(Listing::from_body(&body).unwrap().to_body(), body);
    }
    let old = json!({ "path": "/x", "parent": null, "entries": [], "error": "raw" });
    assert_eq!(Listing::from_body(&old).unwrap().to_body(), old);
    for reason in [json!(null), json!(1), json!(false), json!([]), json!({})] {
        let mut bad = old.clone();
        bad["reason"] = reason;
        assert!(Listing::from_body(&bad).is_err());
    }
}

// --------------------------------------------- what the vectors have to say

/// The two refusal vocabularies are closed here, and each `ALL` must list
/// every variant. Every walk over the words, including the exemplars in both
/// conformance generators, iterates `ALL`, so a variant missing from a list is
/// a word the phone's tables are never checked against.
///
/// The matches below deliberately have no catch-all arm. A variant added to
/// either enum but not to its list makes this test **fail to compile**, the
/// same technique `lifecycle::next` in `tunel-cp` uses so that a new resident
/// state cannot be added unnoticed. Asserting a length would check nothing,
/// because a fixed-size array's length does not change when a variant is
/// added to the enum.
#[test]
fn the_refusal_vocabularies_are_closed_lists() {
    fn command_is_listed(command: RefusedCommand) -> bool {
        match command {
            RefusedCommand::DictateBegin
            | RefusedCommand::Stop
            | RefusedCommand::ApprovalResponse
            | RefusedCommand::Launch
            | RefusedCommand::Resume
            | RefusedCommand::Forget
            | RefusedCommand::ForgetMany
            | RefusedCommand::CancelNative
            | RefusedCommand::Chat
            | RefusedCommand::Notify
            | RefusedCommand::DeployResponse
            | RefusedCommand::DeployEnroll
            | RefusedCommand::Preview
            | RefusedCommand::Compact
            | RefusedCommand::SetHarnessModel
            | RefusedCommand::RevokeDevice
            | RefusedCommand::UsageLimits
            | RefusedCommand::LaunchModels
            | RefusedCommand::OpenApp
            | RefusedCommand::RootResponse
            | RefusedCommand::WriteFile => RefusedCommand::ALL.contains(&command),
        }
    }
    fn reason_is_listed(reason: RefusalReason) -> bool {
        match reason {
            RefusalReason::MissingField
            | RefusalReason::WrongType
            | RefusalReason::UnknownField
            | RefusalReason::UnknownAction
            | RefusalReason::Malformed
            | RefusalReason::UnknownModel
            | RefusalReason::Stale
            | RefusalReason::Replayed => RefusalReason::ALL.contains(&reason),
        }
    }
    fn launch_refusal_is_listed(reason: LaunchRefusal) -> bool {
        match reason {
            LaunchRefusal::ModelNotOffered => LaunchRefusal::ALL.contains(&reason),
        }
    }
    for reason in LaunchRefusal::ALL {
        assert!(
            launch_refusal_is_listed(reason),
            "{reason:?} is not in LaunchRefusal::ALL",
        );
    }
    fn rename_refusal_is_listed(reason: RenameRefusal) -> bool {
        match reason {
            RenameRefusal::Blank | RenameRefusal::TooLong => RenameRefusal::ALL.contains(&reason),
        }
    }
    fn app_refusal_is_listed(reason: AppRefusal) -> bool {
        match reason {
            AppRefusal::NotAnApp
            | AppRefusal::BadManifest
            | AppRefusal::StartFailed
            | AppRefusal::ResourceSafetyUnavailable
            | AppRefusal::DiskEmergency
            | AppRefusal::DiskSafetyUnavailable
            | AppRefusal::Exited
            | AppRefusal::NotReady
            | AppRefusal::EntryFailed
            | AppRefusal::ListensBeyondLoopback
            | AppRefusal::RefusesFraming
            | AppRefusal::PortUnavailable
            | AppRefusal::NoFreePort
            | AppRefusal::Superseded => AppRefusal::ALL.contains(&reason),
        }
    }
    for reason in RenameRefusal::ALL {
        assert!(
            rename_refusal_is_listed(reason),
            "{reason:?} is not in RenameRefusal::ALL",
        );
    }
    for reason in AppRefusal::ALL {
        assert!(
            app_refusal_is_listed(reason),
            "{reason:?} is not in AppRefusal::ALL",
        );
    }
    for command in RefusedCommand::ALL {
        assert!(
            command_is_listed(command),
            "{command:?} is not in RefusedCommand::ALL",
        );
    }
    for reason in RefusalReason::ALL {
        assert!(
            reason_is_listed(reason),
            "{reason:?} is not in RefusalReason::ALL",
        );
    }
}

/// Every word of both vocabularies appears in the checked-in file, which is
/// the only input the phone's half of this check can read.
///
/// `refusal_pairs` zips two lists of different lengths and the derivation
/// deduplicates by artefact, so "the lists are complete" and "the file names
/// every word" are separate claims, and this test checks the second. It looks
/// only at exemplars, because a mutant carrying a word is bytes no writer
/// produces.
#[test]
fn the_refused_exemplars_name_every_word_of_both_vocabularies() {
    let (_, suite) = suites()
        .into_iter()
        .find(|(name, _)| *name == "server-payload.json")
        .expect("the payload suite is generated");
    let words = |field: &str| -> BTreeSet<String> {
        suite
            .cases
            .iter()
            .filter(|c| c.shape == "refused" && c.mutation.is_none())
            .filter_map(|c| {
                c.input
                    .json
                    .as_ref()?
                    .get(field)?
                    .as_str()
                    .map(String::from)
            })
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

/// A vector set with no refused case checks nothing. The test runs per shape
/// rather than over the total, because a total stays true while one shape
/// loses all its cases.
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

/// Readers report failures by id and reviews cite cases by id, so two cases
/// with one name would make a report point at the wrong bytes. Deduplication
/// is by artefact and cannot catch this, because two different artefacts can
/// be reached by paths that produce the same name.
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

/// A derived mutant can produce the same artefact as an exemplar (a resident
/// that ended with no exit code is the `coded` exemplar with its code nulled),
/// and only one of the two is kept. If the mutant were kept, a shape this
/// server writes routinely would be recorded as a fault, and every other
/// assertion here would still pass.
#[test]
fn every_exemplar_the_writer_builds_is_a_case_in_its_own_right() {
    for (shapes, file) in [
        (payload_shapes(), "server-payload.json"),
        (action_shapes(), "signed-action.json"),
        (envelope_shapes(), "envelope.json"),
        (dictation_shapes(), "dictation-result.json"),
    ] {
        let suite = suites()
            .into_iter()
            .find(|(name, _)| *name == file)
            .unwrap_or_else(|| panic!("no suite {file}"))
            .1;
        let present: BTreeSet<&str> = suite
            .cases
            .iter()
            .filter(|c| c.mutation.is_none())
            .map(|c| c.id.as_str())
            .collect();
        for shape in &shapes {
            for (exemplar, _) in &shape.exemplars {
                let id = format!("{}.{}", shape.name, exemplar);
                assert!(
                    present.contains(id.as_str()),
                    "{file}: {id} is a shape the writer builds and is not a case of its own; \
                     a mutant of another exemplar has taken its artefact",
                );
            }
        }
    }
}

/// One case per field, per mutation, at every path. This coverage defines
/// how far the vectors establish that the two languages agree.
///
/// The test walks the exemplars again and requires each case to exist,
/// rather than counting, because a count stays true when one field's cases
/// are replaced by another's.
#[test]
fn every_field_of_every_exemplar_has_a_case_per_mutation() {
    for (name, suite) in suites() {
        let ids: BTreeSet<&str> = suite.cases.iter().map(|c| c.id.as_str()).collect();
        let inputs: BTreeSet<String> = suite.cases.iter().map(|c| c.input.key()).collect();
        for case in suite.cases.iter().filter(|c| c.mutation.is_none()) {
            let value = match (&case.input.json, &case.input.text) {
                (Some(v), None) => v.clone(),
                (None, Some(t)) => serde_json::from_str(t).expect("an exemplar is JSON"),
                _ => unreachable!(),
            };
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
                    // A derived case can produce the same artefact as one an
                    // earlier exemplar of the same shape produced. It is then
                    // dropped as a duplicate, and the artefact is still
                    // covered.
                    let produced = artefact(
                        suite.subject,
                        match op {
                            "remove" => without(&value, &pointer),
                            "retype" => with(&value, &pointer, wrong_type(&at)),
                            "empty" => with(&value, &pointer, json!("")),
                            _ => with(&value, &pointer, Value::Null),
                        },
                    );
                    assert!(
                        ids.contains(want.as_str()) || inputs.contains(&produced.key()),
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
                            &artefact(suite.subject, with_surplus(&value, &object, SURPLUS_FIELD),)
                                .key()
                        ),
                    "{name}: nothing covers {want}",
                );
            }
        }
    }
}

/// Checks each suite's `unknown_fields` declaration against its cases rather
/// than trusting the header. Tolerating unknown fields is the operator's
/// chosen policy: it lets the protocol add fields without a version bump, and
/// a bump leaves a phone showing nothing until the app is force-closed.
#[test]
fn unknown_fields_are_refused_in_a_signed_payload_and_nowhere_else() {
    for (name, suite) in suites() {
        let want = match suite.unknown_fields {
            "rejected" => "reject",
            "tolerated" => "accept",
            other => panic!("{name}: unknown strictness {other}"),
        };
        let mut checked = 0;
        for case in &suite.cases {
            let Some(mutation) = &case.mutation else {
                continue;
            };
            // Only at the top level of a payload. A signed payload refuses
            // unknown fields in its own field set, and a value it carries
            // unparsed, such as an approval's suggestion, is not part of it.
            if mutation.op != "unknown_field" || mutation.path.as_deref() != Some("") {
                continue;
            }
            assert_eq!(
                case.verdict["rust"].outcome, want,
                "{name}: {} contradicts the declared strictness",
                case.id,
            );
            checked += 1;
        }
        assert_eq!(
            checked,
            suite
                .cases
                .iter()
                .filter(|c| c.mutation.is_none() && c.shape != "*")
                .count(),
            "{name}: every exemplar carries the surplus-field case, not a sample of them",
        );
    }
}

/// The sides disagree exactly where the table says they do, and nowhere else.
///
/// Checked in **both directions** rather than as a count, because a new
/// disagreement appearing while another vanished would leave a count
/// unchanged. A disagreement no line here covers is an undeclared divergence,
/// and a line covering no disagreement is a claim that is no longer true.
///
/// The lines use the leniency table's path forms, with [`path_covers`] as the
/// one matcher, so a prefix line covers everything below the pointer it names.
/// The paths under a prefix are derived, one per member of every array, and a
/// list of them would be too long to review for gaps. The prefix loses
/// granularity only inside the declared prefix, which is what declaring it
/// means.
#[test]
fn the_two_sides_disagree_exactly_where_the_writer_and_the_reader_do() {
    let mut found: BTreeSet<(&str, String)> = BTreeSet::new();
    for (_, suite) in suites() {
        if !suite.sides.contains(&"ts") {
            continue;
        }
        for case in &suite.cases {
            if case.verdict["rust"].outcome == case.verdict["ts"].outcome {
                continue;
            }
            let path = case
                .mutation
                .as_ref()
                .and_then(|m| m.path.clone())
                .unwrap_or_else(|| "*".into());
            found.insert((case.shape, path));
        }
    }
    let want: &[(&str, &str)] = &[
        // The whole shape. A client that refused a heartbeat would hide the
        // kill-switch warning, so the client must accept every case here.
        ("heartbeat", "*"),
        ("heartbeat", "/t"),
        ("chat_ack", "/delivered"),
        ("chat_ack", "/reason"),
        ("launch_ack", "/reason"),
        // Anything inside a row of a device listing. The client drops the row
        // and draws the rest, while this crate refuses the body.
        ("device_list", "/devices/*"),
    ];

    let undeclared: Vec<String> = found
        .iter()
        .filter(|(shape, path)| {
            !want
                .iter()
                .any(|(s, p)| s == shape && path_covers(p, Some(path)))
        })
        .map(|(shape, path)| format!("{shape} at {path}"))
        .collect();
    assert!(
        undeclared.is_empty(),
        "a must-reject exemplar belongs to a side, and these disagreements are declared \
         nowhere: {undeclared:?}",
    );

    let barren: Vec<String> = want
        .iter()
        .filter(|(s, p)| {
            !found
                .iter()
                .any(|(shape, path)| s == shape && path_covers(p, Some(path)))
        })
        .map(|(shape, path)| format!("{shape} at {path}"))
        .collect();
    assert!(
        barren.is_empty(),
        "these lines claim a disagreement no case exhibits: {barren:?}",
    );
}

/// A refusal class is read back from a durable trace long after the event,
/// so a case recorded under the wrong class describes a fault that did not
/// happen.
#[test]
fn a_signed_refusal_reports_the_class_the_operator_will_read() {
    let suite = suites()
        .into_iter()
        .find(|(name, _)| *name == "signed-action.json")
        .expect("the signed suite")
        .1;
    let fault = |id: &str| {
        suite
            .cases
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("no case {id}"))
            .verdict["rust"]
            .fault
    };
    assert_eq!(fault("stop.stop.remove.model_id"), Some("missing_field"));
    assert_eq!(fault("stop.stop.retype.model_id"), Some("wrong_type"));
    assert_eq!(fault("stop.stop.unknown_field"), Some("unknown_field"));
    assert_eq!(fault("stop.structural.unknown_mode"), Some("wrong_type"));
    assert_eq!(
        fault("any.structural.unknown_action"),
        Some("unknown_action")
    );
    assert_eq!(fault("any.structural.not_an_object"), Some("malformed"));
    // `serde` reports an unknown mode and an unknown action in identical
    // words. Recording the first as the second would name the wrong field.
    assert_ne!(
        fault("stop.structural.unknown_mode"),
        fault("any.structural.unknown_action"),
    );
}

/// The envelope tolerates unknown fields, which is why the strict per-kind
/// layer sits above it. This is pinned here as well as in `frame.rs`'s own
/// test because another language reads these files.
#[test]
fn the_envelope_tolerates_what_it_does_not_know_and_refuses_a_version_it_cannot_speak() {
    let suite = suites()
        .into_iter()
        .find(|(name, _)| *name == "envelope.json")
        .expect("the envelope suite")
        .1;
    let case = |id: &str| {
        suite
            .cases
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("no case {id}"))
    };
    assert_eq!(case("frame.record.unknown_field").verdict["rust"], ACCEPT);
    assert_eq!(
        case("frame.structural.version_too_new").verdict["rust"],
        reject("version"),
    );
    // The envelope accepts a piece of a split record like any other frame.
    // The kind-level body types refuse a piece by name, and that refusal
    // belongs to the body layer, not the envelope.
    assert_eq!(case("frame.piece").verdict["rust"], ACCEPT);
}
