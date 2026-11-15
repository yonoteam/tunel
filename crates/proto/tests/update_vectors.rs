//! Conformance vectors for the phone-approved-deploy wire types in
//! `crates/proto/src/update.rs`.
//!
//! This is a smaller version of the drift-checked generator in
//! `crates/proto/tests/vectors.rs`: it fixes an exemplar Rust value per shape,
//! serializes it, and checks the bytes against a file on disk, so a change to
//! a struct's shape shows up as a diff in a file review actually sees rather
//! than as a hand-maintained document that can silently stop matching the
//! types. It does not reproduce that file's mechanical per-field mutation
//! derivation — see `crates/proto/tests/vectors/README.md` for what that
//! buys — because this round's job is the types themselves and a handful of
//! hand-picked reject cases that prove [`ServerPayload::check`] actually
//! runs; the wider derivation is for whichever task builds the TypeScript
//! side to grow into once it exists.
//!
//! Six suites: `deploy_card.json`, `deploy_result.json` and
//! `deploy_fingerprint.json` for the three `ServerPayload` bodies the phone
//! reads off the `update` channel, `deploy_link.json` and
//! `deploy_response_envelope.json` for the card.sock internal-link shapes,
//! and `deploy_inner.json` — `subject: "text"`, `signed: true` — for
//! [`deploy_inner_string`]'s canonical form, on the same footing
//! `proto/signed-action.json` gives the outer signed actions: a signature
//! covers bytes, not a parsed value, so the vector carries the bytes
//! themselves rather than something a reader might re-serialize differently.
//!
//! Every file here is shaped exactly the way `crates/proto/tests/vectors.rs`
//! shapes its own — `signed`, `asymmetries` and `input: {json: …}` /
//! `input: {text: …}` included, even where `asymmetries` is empty and `sides`
//! names `"rust"` alone — because `tests/vectors/README.md` and
//! `pwa/test/vectors.test.ts` both read every field of that shape
//! unconditionally once a suite declares the `ts` side, and a file that is
//! only accidentally correct today because nothing reads it yet is exactly
//! the kind of drift this format exists to catch instead of cause.
//! `deploy_card.json`, `deploy_result.json`, `deploy_fingerprint.json` and
//! `deploy_inner.json` now declare `"ts"` too, once `pwa/src/frame-body.ts`
//! grew readers for them; `deploy_link.json` and `deploy_response_envelope.json`
//! stay `rust`-only — neither is a shape the phone ever reads off the wire.
//!
//! Regenerate with:
//! ```text
//! TUNEL_UPDATE_VECTORS=1 cargo test -p proto --test update_vectors
//! ```
//! Then read the diff — a change to it is a change to this part of the
//! protocol.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use proto::payload::{PayloadError, ServerPayload};
use proto::update::{
    deploy_inner_string, root_inner_string, DeployCard, DeployFingerprint, DeployOutcome,
    DeployResponseInner, DeployResult, DeployTarget, RootCard, RootOutcome, RootResult,
    TunToUpdater, UpdaterToTun, DEPLOY_CARD, DEPLOY_COMMIT, DEPLOY_ENROLL, DEPLOY_FINGERPRINT,
    DEPLOY_INNER_ACTION, DEPLOY_RESPONSE, DEPLOY_RESULT, ROOT_CARD, ROOT_CARD_MAX_BYTES,
    ROOT_INNER_ACTION, ROOT_RESULT, UPDATE,
};
use serde::Serialize;
use serde_json::{json, Value};

const FORMAT: &str = "tunel-vectors/1";
const GENERATOR: &str = "crates/proto/tests/update_vectors.rs";

/// The subdirectory this generator owns under `tests/vectors/`, following the
/// one-directory-per-generator rule in `tests/vectors/README.md`. Named
/// `proto-update` rather than reusing `proto` — `crates/proto/tests/vectors.rs`
/// already owns that one, and two generators writing the same directory would
/// each report files the other one wrote as drift.
const OWNED_DIR: &str = "proto-update";

/// The word `crates/proto/src/payload.rs::ServerPayload::from_body` reports
/// for a required field `serde` refused to find at all — the fault every
/// remove-op case in this file declares.
const MALFORMED_FAULT: &str = "malformed";

#[derive(Serialize)]
struct Suite {
    format: &'static str,
    suite: &'static str,
    generator: &'static str,
    surface: &'static str,
    /// What a parser is handed: `json` — `input.json`, which a reader may
    /// re-serialize; `text` — `input.text`, verbatim, because
    /// `deploy_inner.json`'s subject is bytes a signature covers and a
    /// re-serialized value is not guaranteed to be the same bytes.
    subject: &'static str,
    /// Whether an unknown field is refused. `deploy_card.json`,
    /// `deploy_result.json` and `deploy_link.json` are read the way
    /// `crate::payload` bodies and `crate::link`'s internal-link enums
    /// already are: tolerant, so the protocol can grow without a version
    /// bump. `deploy_inner.json` is `"rejected"`, on `proto/signed-action.json`'s
    /// footing: a field this crate's signature does not cover changes the
    /// meaning of what gets signed, the same reasoning that closes the outer
    /// signed actions.
    unknown_fields: &'static str,
    /// Whether this suite's cases are read from a signature's own bytes.
    /// `true` only for `deploy_inner.json` — see its doc comment.
    signed: bool,
    /// `deploy_card.json`, `deploy_result.json`, `deploy_fingerprint.json`
    /// and `deploy_inner.json` name `"ts"` now that `pwa/src/frame-body.ts`
    /// reads those shapes; `deploy_link.json` and
    /// `deploy_response_envelope.json` stay `"rust"`-only — see
    /// `tests/vectors/README.md`'s note that a suite declaring no side is one
    /// a reader skips rather than fails on.
    sides: Vec<&'static str>,
    /// Always empty in this file: nothing here has a second side yet to
    /// disagree with. Present, rather than omitted, because
    /// `pwa/test/vectors.test.ts` iterates `suite.asymmetries` unconditionally
    /// once a suite's `sides` includes `"ts"` — an absent key would be
    /// `undefined` there rather than an empty list, which is a crash the day
    /// this file grows a `ts` side and not before, which is exactly the kind
    /// of failure that must not wait for that day to be caught.
    asymmetries: Vec<Asymmetry>,
    shapes: BTreeMap<&'static str, ShapeInfo>,
    cases: Vec<Case>,
}

#[derive(Serialize)]
struct Asymmetry {
    shape: &'static str,
    path: &'static str,
    rejected_by: Vec<&'static str>,
    accepted_by: Vec<&'static str>,
    why: &'static str,
}

#[derive(Serialize)]
struct ShapeInfo {
    kinds: Vec<&'static str>,
    note: &'static str,
}

#[derive(Serialize)]
struct Case {
    id: String,
    shape: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    mutation: Option<Mutation>,
    note: &'static str,
    input: Input,
    verdict: BTreeMap<&'static str, Verdict>,
}

/// The JSON-pointer an asymmetry declaration targets, on
/// `crates/proto/tests/vectors.rs`'s own `Mutation` shape (`op`, `path`).
/// This generator otherwise carries no per-field mechanical mutation walk —
/// see the module doc comment — so `None` on every case but the one
/// hand-written exemplar that needs a narrower asymmetry than "the whole
/// shape disagrees."
#[derive(Serialize)]
struct Mutation {
    op: &'static str,
    path: &'static str,
}

/// A case's artefact: exactly one of `json` (a value a reader may
/// re-serialize) or `text` (bytes a reader must feed a parser verbatim). Same
/// shape and reasoning as `crates/proto/tests/vectors.rs`'s own `Input`.
#[derive(Serialize, Clone, PartialEq, Debug)]
struct Input {
    #[serde(skip_serializing_if = "Option::is_none")]
    json: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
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
}

#[derive(Serialize, PartialEq, Eq, Debug)]
struct Verdict {
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    fault: Option<&'static str>,
}

fn accept(id: impl Into<String>, shape: &'static str, note: &'static str, input: Input) -> Case {
    let mut verdict = BTreeMap::new();
    verdict.insert(
        "rust",
        Verdict {
            outcome: "accept",
            fault: None,
        },
    );
    Case {
        id: id.into(),
        shape,
        mutation: None,
        note,
        input,
        verdict,
    }
}

fn reject(
    id: impl Into<String>,
    shape: &'static str,
    note: &'static str,
    input: Input,
    fault: &'static str,
) -> Case {
    let mut verdict = BTreeMap::new();
    verdict.insert(
        "rust",
        Verdict {
            outcome: "reject",
            fault: Some(fault),
        },
    );
    Case {
        id: id.into(),
        shape,
        mutation: None,
        note,
        input,
        verdict,
    }
}

/// Names the JSON pointer an asymmetry declaration should target for this
/// case, rather than the whole-shape `"*"` a case with no `mutation` reads as
/// in `pwa/test/vectors.test.ts`'s `pathOf`. Used exactly once today — see
/// `deploy_result.unknown_outcome` — for a disagreement that really is about
/// one field, not the whole shape, and would otherwise force a broader `"*"`
/// declaration than the argument actually is.
fn with_mutation(mut case: Case, op: &'static str, path: &'static str) -> Case {
    case.mutation = Some(Mutation { op, path });
    case
}

/// Adds a `"ts"` verdict to a case already carrying a `"rust"` one — the same
/// pattern `deploy_inner_suite` below uses, factored out now that two more
/// suites need it. `fault` is never carried: `pwa/test/vectors.test.ts`'s
/// `Verdict` reads a TS parser's own sentence past rather than through this
/// side's closed vocabulary, exactly as the format's `README.md` documents.
fn with_ts(mut case: Case, outcome: &'static str) -> Case {
    case.verdict.insert(
        "ts",
        Verdict {
            outcome,
            fault: None,
        },
    );
    case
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

/// Removes one member from a JSON value at a `/`-separated pointer, the way
/// `crates/proto/tests/vectors.rs`'s own `without` does — reimplemented
/// locally rather than shared, since it is a few lines and pulling in that
/// file's whole derivation machinery for one helper would be the wrong trade.
fn without(root: &Value, pointer: &str) -> Value {
    let mut out = root.clone();
    let cut = pointer.rfind('/').expect("a member pointer has a parent");
    let token = &pointer[cut + 1..];
    match out
        .pointer_mut(&pointer[..cut])
        .unwrap_or_else(|| panic!("{pointer} has a parent in {root}"))
    {
        Value::Object(map) => {
            map.remove(token);
        }
        Value::Array(items) => {
            items.remove(token.parse::<usize>().expect("an array token is an index"));
        }
        other => unreachable!("a member of {other}"),
    }
    out
}

// -------------------------------------------------------------- exemplars

fn staged_targets() -> Vec<DeployTarget> {
    vec![
        DeployTarget {
            name: "tunel-cp".into(),
            bytes: 8_388_608,
        },
        DeployTarget {
            name: "tunneld".into(),
            bytes: 6_291_456,
        },
    ]
}

fn card_with_claims() -> DeployCard {
    DeployCard {
        request_id: "dr-a1b2c3".into(),
        bundle_sha256: "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08".into(),
        short_hash: "9f86d081".into(),
        serial: 42,
        targets: staged_targets(),
        staged_at: 1_700_000_000_000,
        expires_at: 1_700_000_900_000,
        provenance: "ci-build-1287".into(),
        claimed_commit: Some("f87157dabc1234567890abcdef1234567890abcd".into()),
        claimed_summary: Some("fix: h2 0.4.16, closing a RUSTSEC advisory".into()),
        watchdog: false,
        previous_rollback_failed: false,
    }
}

/// A card whose staging process offered no git information at all — the
/// common case for a build that did not run from a checkout, and the reason
/// `claimed_commit`/`claimed_summary` are `Option` rather than defaulted to
/// an empty string.
fn card_without_claims() -> DeployCard {
    DeployCard {
        request_id: "dr-d4e5f6".into(),
        bundle_sha256: "3b3b8e37e9d4b7d1c7b8f4e2a1c9d6f5e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3".into(),
        short_hash: "3b3b8e37".into(),
        serial: 1,
        targets: staged_targets(),
        staged_at: 1_700_000_000_000,
        expires_at: 1_700_000_900_000,
        provenance: "manual-upload".into(),
        claimed_commit: None,
        claimed_summary: None,
        watchdog: false,
        previous_rollback_failed: false,
    }
}

fn result_installed() -> DeployResult {
    DeployResult {
        request_id: "dr-a1b2c3".into(),
        serial: 42,
        outcome: DeployOutcome::Installed,
        message: "restarted tunel-cp and tunneld".into(),
        candidate_build: None,
        reason: None,
        outstanding_rollback_failure: false,
    }
}

fn result_refused() -> DeployResult {
    DeployResult {
        request_id: "dr-d4e5f6".into(),
        serial: 1,
        outcome: DeployOutcome::Refused,
        message: "no such request".into(),
        candidate_build: None,
        reason: None,
        outstanding_rollback_failure: false,
    }
}

fn result_rolled_back() -> DeployResult {
    DeployResult {
        request_id: "dr-a1b2c3".into(),
        serial: 42,
        outcome: DeployOutcome::RolledBack,
        message: "the new tunneld failed its own health check".into(),
        candidate_build: None,
        reason: None,
        outstanding_rollback_failure: false,
    }
}

// ------------------------------------------------------------ deploy_card

fn deploy_card_suite() -> Suite {
    let mut shapes = BTreeMap::new();
    shapes.insert(
        "deploy_card",
        ShapeInfo {
            kinds: vec![DEPLOY_CARD],
            note: "a build staged in quarantine, offered to the phone as something to approve",
        },
    );

    let with_claims = card_with_claims();
    let without_claims = card_without_claims();
    let claimed_body = with_claims.to_body();

    let mut missing_request_id = with_claims.clone();
    missing_request_id.request_id = String::new();
    let mut missing_hash = with_claims.clone();
    missing_hash.bundle_sha256 = String::new();
    let mut short_hash = with_claims.clone();
    // 63 characters: one short of a SHA-256 digest's hex encoding. The exact
    // slip this suite once pinned by accident — see `DeployCard::check`'s `is_lowercase_sha256_hex`.
    short_hash.bundle_sha256 =
        "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a".into();

    let mut watchdog_card = without_claims.clone();
    watchdog_card.watchdog = true;
    watchdog_card.previous_rollback_failed = true;

    let cases = vec![
        with_ts(
            accept(
                "deploy_card.watchdog",
                "deploy_card",
                "a card whose install will run under the watchdog, after a rollback that failed",
                Input::json(watchdog_card.to_body()),
            ),
            "accept",
        ),
        with_ts(
            accept(
                "deploy_card.claimed",
                "deploy_card",
                "a card carrying the staging process's own account of its commit and summary",
                Input::json(claimed_body.clone()),
            ),
            "accept",
        ),
        with_ts(
            accept(
                "deploy_card.unclaimed",
                "deploy_card",
                "a card whose staging process offered no git information at all",
                Input::json(without_claims.to_body()),
            ),
            "accept",
        ),
        with_ts(
            reject(
                "deploy_card.empty_request_id",
                "deploy_card",
                "an empty request_id correlates with nothing a phone or updater can match it against",
                Input::json(missing_request_id.to_body()),
                payload_fault(&PayloadError::Empty {
                    field: "request_id",
                }),
            ),
            "reject",
        ),
        with_ts(
            reject(
                "deploy_card.empty_bundle_sha256",
                "deploy_card",
                "an empty hash is the one field the inner signature binds, so a card without it \
                 authorizes nothing nameable",
                Input::json(missing_hash.to_body()),
                payload_fault(&PayloadError::Empty {
                    field: "bundle_sha256",
                }),
            ),
            "reject",
        ),
        with_ts(
            reject(
                "deploy_card.short_bundle_sha256",
                "deploy_card",
                "a hash one character short of a SHA-256 digest's hex encoding is not a smaller \
                 version of the card's account of itself, it is a shape no digest can produce",
                Input::json(short_hash.to_body()),
                payload_fault(&PayloadError::Invalid {
                    field: "bundle_sha256",
                    want: "64 lowercase hex characters",
                }),
            ),
            // The TS reader checks this exact shape too — 64 lowercase hex
            // characters — on `is_lowercase_sha256_hex`'s own reasoning:
            // `bundle_sha256` is the fact the whole card's account rests on,
            // so a malformed one is refused rather than rendered and trusted.
            // No asymmetry here; both sides refuse it.
            "reject",
        ),
        with_ts(
            reject(
                "deploy_card.missing_serial",
                "deploy_card",
                "serial's zero is a real staging attempt, not an absent value, so there is no \
                 default an absent serial could safely read through",
                Input::json(without(&claimed_body, "/serial")),
                MALFORMED_FAULT,
            ),
            "reject",
        ),
        with_ts(
            reject(
                "deploy_card.missing_staged_at",
                "deploy_card",
                "staged_at's zero is the epoch, a real instant, so an absent staged_at cannot \
                 default to it without claiming a build was staged at the epoch",
                Input::json(without(&claimed_body, "/staged_at")),
                MALFORMED_FAULT,
            ),
            "reject",
        ),
        with_ts(
            reject(
                "deploy_card.missing_expires_at",
                "deploy_card",
                "expires_at's zero is the epoch too, and defaulting it would make an absent \
                 expiry silently already expired rather than refused",
                Input::json(without(&claimed_body, "/expires_at")),
                MALFORMED_FAULT,
            ),
            "reject",
        ),
        with_ts(
            reject(
                "deploy_card.missing_target_bytes",
                "deploy_card",
                "a target's zero bytes is a real (if strange) size, so an absent one must not \
                 default to it and understate what a tap authorizes touching",
                Input::json(without(&claimed_body, "/targets/0/bytes")),
                MALFORMED_FAULT,
            ),
            "reject",
        ),
    ];

    Suite {
        format: FORMAT,
        suite: "proto.update.deploy_card",
        generator: GENERATOR,
        surface: "the deploy_card frame body, read the way crate::payload bodies are",
        subject: "json",
        unknown_fields: "tolerated",
        signed: false,
        // A later task growing a TypeScript validator for this shape added
        // `ts` here and regenerated — see `pwa/src/frame-body.ts`'s
        // `parseDeployCard`.
        sides: vec!["rust", "ts"],
        asymmetries: vec![],
        shapes,
        cases,
    }
}

// ---------------------------------------------------------- deploy_result

fn deploy_result_suite() -> Suite {
    let mut shapes = BTreeMap::new();
    shapes.insert(
        "deploy_result",
        ShapeInfo {
            kinds: vec![DEPLOY_RESULT],
            note: "what became of an install the phone approved",
        },
    );

    let installed = result_installed();
    let mut missing_request_id = installed.clone();
    missing_request_id.request_id = String::new();

    // Not built from a typed `DeployResult`: `DeployOutcome` has no fourth
    // variant to construct, which is the whole point of this case — the word
    // exists only as bytes on the wire, never as a Rust value.
    let mut unknown_outcome = installed.to_body();
    unknown_outcome["outcome"] = json!("pending");

    let mut awaiting = result_installed();
    awaiting.outcome = DeployOutcome::AwaitingCommit;
    awaiting.candidate_build = Some("tunel-shell-0123abcd".into());
    let mut rollback_failed = result_installed();
    rollback_failed.outcome = DeployOutcome::RollbackFailed;
    rollback_failed.outstanding_rollback_failure = true;
    let mut rolled_back_with_reason = result_rolled_back();
    rolled_back_with_reason.reason = Some("no_device_reached".into());
    rolled_back_with_reason.candidate_build = Some("tunel-shell-0123abcd".into());

    let mut withdrawn = result_refused();
    withdrawn.outcome = DeployOutcome::Withdrawn;
    withdrawn.message = String::new();

    let cases = vec![
        with_ts(
            accept(
                "deploy_result.withdrawn",
                "deploy_result",
                "the staged build was cancelled or expired; a phone ends that card and draws nothing",
                Input::json(withdrawn.to_body()),
            ),
            "accept",
        ),
        with_ts(
            accept(
                "deploy_result.awaiting_commit",
                "deploy_result",
                "the new build is running under the watchdog and waits for a commit",
                Input::json(awaiting.to_body()),
            ),
            "accept",
        ),
        with_ts(
            accept(
                "deploy_result.rollback_failed",
                "deploy_result",
                "a rollback was attempted and did not restore the previous build",
                Input::json(rollback_failed.to_body()),
            ),
            "accept",
        ),
        with_ts(
            accept(
                "deploy_result.rolled_back_with_reason",
                "deploy_result",
                "a rollback that says why it happened and which build it undid",
                Input::json(rolled_back_with_reason.to_body()),
            ),
            "accept",
        ),
        with_ts(
            accept(
                "deploy_result.installed",
                "deploy_result",
                "the ordinary outcome",
                Input::json(installed.to_body()),
            ),
            "accept",
        ),
        with_ts(
            accept(
                "deploy_result.refused",
                "deploy_result",
                "a commit named a request the updater does not hold",
                Input::json(result_refused().to_body()),
            ),
            "accept",
        ),
        with_ts(
            accept(
                "deploy_result.rolled_back",
                "deploy_result",
                "an install that failed its own health check and was reverted",
                Input::json(result_rolled_back().to_body()),
            ),
            "accept",
        ),
        with_ts(
            reject(
                "deploy_result.empty_request_id",
                "deploy_result",
                "an empty request_id correlates with nothing the phone asked about",
                Input::json(missing_request_id.to_body()),
                payload_fault(&PayloadError::Empty {
                    field: "request_id",
                }),
            ),
            "reject",
        ),
        with_ts(
            with_mutation(
                reject(
                    "deploy_result.unknown_outcome",
                    "deploy_result",
                    "an outcome word outside DeployOutcome's closed Rust enum — refused here \
                     because there is no #[serde(other)] fallback, not because of a considered \
                     rule that a fourth outcome must be unreadable. The TypeScript reader treats \
                     outcome as open text instead, on `kind`/`state`'s footing, so a newer \
                     server's result still shows the operator its own request_id, serial and — \
                     above all — its free-text message rather than nothing at all, at the moment \
                     they are checking whether their approved install broke the server",
                    Input::json(unknown_outcome),
                    MALFORMED_FAULT,
                ),
                "retype",
                "/outcome",
            ),
            "accept",
        ),
    ];

    Suite {
        format: FORMAT,
        suite: "proto.update.deploy_result",
        generator: GENERATOR,
        surface: "the deploy_result frame body, read the way crate::payload bodies are",
        subject: "json",
        unknown_fields: "tolerated",
        signed: false,
        // A later task growing a TypeScript validator for this shape added
        // `ts` here and regenerated — see `pwa/src/frame-body.ts`'s
        // `parseDeployResult`.
        sides: vec!["rust", "ts"],
        asymmetries: vec![Asymmetry {
            shape: "deploy_result",
            path: "/outcome",
            rejected_by: vec!["rust"],
            accepted_by: vec!["ts"],
            why: "DeployOutcome is a closed Rust enum with no #[serde(other)] fallback, so an \
                  unrecognised word fails deserialization before ServerPayload::check ever runs. \
                  The TypeScript reader deliberately does not mirror that closedness: outcome is \
                  read the same way kind/state are, as open text, so a phone talking to a newer \
                  server still shows request_id, serial and message rather than refusing the \
                  whole body over one unfamiliar word.",
        }],
        shapes,
        cases,
    }
}

// -------------------------------------------------------------- deploy_link

fn deploy_link_suite() -> Suite {
    let mut shapes = BTreeMap::new();
    shapes.insert(
        "updater_to_tun",
        ShapeInfo {
            kinds: vec![],
            note: "the updater daemon speaking to tunneld, on card.sock",
        },
    );
    shapes.insert(
        "tun_to_updater",
        ShapeInfo {
            kinds: vec![],
            note: "tunneld speaking to the updater daemon, on card.sock",
        },
    );

    let card = UpdaterToTun::Card(card_with_claims());
    let result = UpdaterToTun::Result(result_installed());
    let fingerprint = UpdaterToTun::Fingerprint {
        device_id: "5f2a".into(),
        fingerprint: "SHA256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
            .into(),
        nonce: "n-enroll-1".into(),
    };

    let response = TunToUpdater::Response {
        device_id: "5f2a".into(),
        payload: json!({
            "action": "deploy_response",
            "request_id": "dr-a1b2c3",
            "decision": "approve",
        }),
    };
    let enroll = TunToUpdater::Enroll {
        device_id: "5f2a".into(),
        deploy_pub: "b0c9d8e7f6a5b4c3d2e1f0a9b8c7d6e5f4a3b2c1d0e9f8a7b6c5d4e3f2a1b0c9".into(),
        nonce: "n-enroll-1".into(),
    };
    let commit = TunToUpdater::Commit {
        device_id: "5f2a".into(),
        request_id: "dr-a1b2c3".into(),
    };

    let cases = vec![
        accept(
            "updater_to_tun.card",
            "updater_to_tun",
            "a staged build offered to the phone",
            Input::json(serde_json::to_value(&card).expect("card serializes")),
        ),
        accept(
            "updater_to_tun.result",
            "updater_to_tun",
            "the answer to a committed deploy",
            Input::json(serde_json::to_value(&result).expect("result serializes")),
        ),
        accept(
            "updater_to_tun.fingerprint",
            "updater_to_tun",
            "the updater's identity, for a phone enrolling a deploy-signing key. nonce is the \
             enroll's own token, echoed back, because tunneld's direct-answer path correlates \
             strictly by nonce",
            Input::json(serde_json::to_value(&fingerprint).expect("fingerprint serializes")),
        ),
        accept(
            "tun_to_updater.response",
            "tun_to_updater",
            "a deploy_response frame forwarded whole; the updater re-verifies the inner \
             signature itself rather than trusting a narrower forward",
            Input::json(serde_json::to_value(&response).expect("response serializes")),
        ),
        accept(
            "tun_to_updater.enroll",
            "tun_to_updater",
            "a deploy_enroll frame: register this device's deploy-signing key. Must itself be \
             signed by the device's identity key — see deploy_inner_string's doc comment — or \
             the deploy_pub it registers is not tied to any enrolled device",
            Input::json(serde_json::to_value(&enroll).expect("enroll serializes")),
        ),
        accept(
            "tun_to_updater.commit",
            "tun_to_updater",
            "a deploy_commit frame. Defined now; not yet reachable from any handler",
            Input::json(serde_json::to_value(&commit).expect("commit serializes")),
        ),
    ];

    Suite {
        format: FORMAT,
        suite: "proto.update.card_sock",
        generator: GENERATOR,
        surface: "the card.sock protocol between tunneld and the updater daemon",
        subject: "json",
        unknown_fields: "tolerated",
        signed: false,
        sides: vec!["rust"],
        asymmetries: vec![],
        shapes,
        cases,
    }
}

// ------------------------------------------------------------- deploy_inner

/// `(id suffix, request_id, bundle_sha256, serial, what the case is for)`.
fn deploy_inner_triples() -> Vec<(&'static str, &'static str, &'static str, u64, &'static str)> {
    vec![
        (
            "ordinary",
            "dr-a1b2c3",
            "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            42,
            "the shape every other case in this file also exercises",
        ),
        (
            "zero_serial",
            "dr-000000",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            0,
            "serial 0 is the first staging attempt, a real value, not an absence — it must \
             canonicalize like any other number, not vanish",
        ),
        (
            "large_serial",
            "dr-999999",
            "3b3b8e37e9d4b7d1c7b8f4e2a1c9d6f5e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3",
            4_294_967_296,
            "a serial past u32 range, to show the field is not silently narrowed",
        ),
        (
            "escaped_request_id",
            "dr-\"a\"\\b",
            "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            7,
            "a request_id containing a quote and a backslash — the case that shows serializing \
             through serde_json rather than concatenating keeps the map from \
             (request_id, bundle_sha256, serial) to output injective",
        ),
    ]
}

fn deploy_inner_suite() -> Suite {
    let mut shapes = BTreeMap::new();
    shapes.insert(
        "deploy_inner",
        ShapeInfo {
            kinds: vec![],
            note: "the canonical bytes an inner deploy signature covers",
        },
    );

    let mut cases: Vec<Case> = deploy_inner_triples()
        .into_iter()
        .map(|(suffix, request_id, bundle_sha256, serial, note)| {
            let text = deploy_inner_string(request_id, bundle_sha256, serial);
            let mut case = accept(
                format!("deploy_inner.{suffix}"),
                "deploy_inner",
                note,
                Input::text(text),
            );
            // Every exemplar here is a well-formed, correctly canonicalized
            // triple, so `ts` accepts it too -- the `pwa/test/vectors.test.ts`
            // reader added alongside declaring this side is measured against
            // exactly this claim, not merely asserted to agree with it.
            case.verdict.insert(
                "ts",
                Verdict {
                    outcome: "accept",
                    fault: None,
                },
            );
            case
        })
        .collect();

    // A reject case: `unknown_fields: "rejected"` is declared metadata but
    // was never exercised by any case here — every exemplar above is
    // well-formed. A fifth field, beyond the four the signature actually
    // covers, must be refused on both sides: `deploy_inner_reconstructs`
    // rebuilds the canonical string from only the three real inputs, which
    // can never equal five-field text; `pwa/test/vectors.test.ts`'s reader
    // refuses anything but exactly four keys for the same reason stated
    // there.
    let surplus_text = json!({
        "action": DEPLOY_INNER_ACTION,
        "bundle_sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
        "request_id": "dr-a1b2c3",
        "serial": 42,
        "a_field_neither_side_ever_signs": true,
    })
    .to_string();
    let mut surplus_case = reject(
        "deploy_inner.surplus_field",
        "deploy_inner",
        "a fifth field beyond the four the signature actually covers is not part of what \
         gets signed, on proto/signed-action.json's footing",
        Input::text(surplus_text),
        "mismatch",
    );
    surplus_case.verdict.insert(
        "ts",
        Verdict {
            outcome: "reject",
            fault: None,
        },
    );
    cases.push(surplus_case);

    Suite {
        format: FORMAT,
        suite: "proto.update.deploy_inner",
        generator: GENERATOR,
        surface: "the canonical byte string an inner deploy signature covers",
        subject: "text",
        // A field neither side's construction emits is not part of what gets
        // signed, on `proto/signed-action.json`'s footing.
        unknown_fields: "rejected",
        signed: true,
        // Declared on both sides now — a phone that must
        // build this exact string to sign it is exactly what needed
        // measuring and was not. `pwa/test/vectors.test.ts` grew a
        // `deploy_inner` reader (its own reimplementation of this function,
        // necessarily — the two sides cannot share code) to be held to it.
        sides: vec!["rust", "ts"],
        asymmetries: vec![],
        shapes,
        cases,
    }
}

// ------------------------------------------- deploy_response_envelope

/// A base `DeployResponseInner`-shaped JSON object with every field present
/// and well-formed, for the reject cases below to remove or retype one field
/// of at a time from.
fn deploy_response_envelope_ordinary() -> Value {
    json!({
        "action": "deploy",
        "request_id": "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6",
        "bundle_sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
        "serial": 3,
        "deploy_sig": "MGludmFsaWQtYnV0LXdlbGwtZm9ybWVkLWJhc2U2NC1zaWduYXR1cmUtcGxhY2Vob2xkZXI=",
    })
}

fn deploy_response_envelope_suite() -> Suite {
    let mut shapes = BTreeMap::new();
    shapes.insert(
        "deploy_response_envelope",
        ShapeInfo {
            kinds: vec![],
            note: "TunToUpdater::Response::payload's shape once the outer signature is \
                   verified: the phone's claimed values plus the inner deploy_sig, checked \
                   against DeployResponseInner (proto::update) for shape only — not the \
                   verification crates/tunel-updated/src/verify.rs applies against a real store",
        },
    );

    let ordinary = deploy_response_envelope_ordinary();

    let mut wrong_type_serial = ordinary.clone();
    wrong_type_serial["serial"] = json!("3");

    // `unknown_fields: "tolerated"` is stated as metadata (see the struct's
    // own doc comment: a field neither side's construction emits today costs
    // nothing to accept and ignore) but is not exercised by its own
    // accept-with-a-surplus-field case here: `DeployResponseInner` has no
    // `deny_unknown_fields`, so it *would* accept one, but re-serializing a
    // parsed value silently drops what it never captured — which would fail
    // `every_accepted_exemplar_round_trips`'s byte-for-byte check for a
    // reason that has nothing to do with this suite's own claim. `deploy_
    // card`/`deploy_result`/`deploy_link` do not carry such a case either,
    // for the same underlying reason.
    let cases = vec![
        accept(
            "deploy_response_envelope.ordinary",
            "deploy_response_envelope",
            "every field present and well-formed — the shape every reject case below \
             removes or retypes one field of",
            Input::json(ordinary.clone()),
        ),
        reject(
            "deploy_response_envelope.missing_action",
            "deploy_response_envelope",
            "action is what a verifier reads before trusting anything else in the payload",
            Input::json(without(&ordinary, "/action")),
            MALFORMED_FAULT,
        ),
        reject(
            "deploy_response_envelope.missing_request_id",
            "deploy_response_envelope",
            "the correlation id a verifier matches against its own pending stage",
            Input::json(without(&ordinary, "/request_id")),
            MALFORMED_FAULT,
        ),
        reject(
            "deploy_response_envelope.missing_bundle_sha256",
            "deploy_response_envelope",
            "the claimed hash a verifier checks against its own quarantined bytes",
            Input::json(without(&ordinary, "/bundle_sha256")),
            MALFORMED_FAULT,
        ),
        reject(
            "deploy_response_envelope.missing_serial",
            "deploy_response_envelope",
            "serial 0 is the first staging attempt, a real value — there is no default an \
             absent serial could safely read through, the same reasoning deploy_card's own \
             missing_serial case states",
            Input::json(without(&ordinary, "/serial")),
            MALFORMED_FAULT,
        ),
        reject(
            "deploy_response_envelope.missing_deploy_sig",
            "deploy_response_envelope",
            "the field the inner signature itself travels in — without it there is nothing \
             for a verifier to check at all",
            Input::json(without(&ordinary, "/deploy_sig")),
            MALFORMED_FAULT,
        ),
        reject(
            "deploy_response_envelope.serial_wrong_type",
            "deploy_response_envelope",
            "a serial spelled as a string is not a smaller version of the field, it is the \
             wrong JSON type entirely",
            Input::json(wrong_type_serial),
            MALFORMED_FAULT,
        ),
    ];

    Suite {
        format: FORMAT,
        suite: "proto.update.deploy_response_envelope",
        generator: GENERATOR,
        surface: "TunToUpdater::Response::payload's shape — field names, the literal \
                  action word, and JSON types only, not the verification a real Store \
                  applies",
        subject: "json",
        // Not itself what a signature covers -- see DeployResponseInner's own doc comment.
        unknown_fields: "tolerated",
        signed: false,
        sides: vec!["rust"],
        asymmetries: vec![],
        shapes,
        cases,
    }
}

// ------------------------------------------------------ deploy_fingerprint

fn deploy_fingerprint_suite() -> Suite {
    let mut shapes = BTreeMap::new();
    shapes.insert(
        "deploy_fingerprint",
        ShapeInfo {
            kinds: vec![DEPLOY_FINGERPRINT],
            note: "the updater's own identity, echoed to a phone enrolling a deploy-signing \
                   key against it — the exact string the operator compares by eye at the desk",
        },
    );

    let ordinary = DeployFingerprint {
        fingerprint: "SHA256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
            .into(),
        nonce: "n-enroll-1".into(),
    };
    let ordinary_body = ordinary.to_body();

    let mut empty_fingerprint = ordinary.clone();
    empty_fingerprint.fingerprint = String::new();
    let mut empty_nonce = ordinary.clone();
    empty_nonce.nonce = String::new();

    let cases = vec![
        with_ts(
            accept(
                "deploy_fingerprint.ordinary",
                "deploy_fingerprint",
                "the shape tunneld actually sends — exactly two fields, no device_id",
                Input::json(ordinary_body.clone()),
            ),
            "accept",
        ),
        with_ts(
            reject(
                "deploy_fingerprint.empty_fingerprint",
                "deploy_fingerprint",
                "an empty fingerprint is not a smaller identity, it is none at all — the one \
                 fact the whole enrolment exists to let the operator check by eye",
                Input::json(empty_fingerprint.to_body()),
                payload_fault(&PayloadError::Empty {
                    field: "fingerprint",
                }),
            ),
            "reject",
        ),
        with_ts(
            reject(
                "deploy_fingerprint.empty_nonce",
                "deploy_fingerprint",
                "an empty nonce matches no enroll a phone's direct-answer path can correlate it \
                 against",
                Input::json(empty_nonce.to_body()),
                payload_fault(&PayloadError::Empty { field: "nonce" }),
            ),
            "reject",
        ),
        with_ts(
            reject(
                "deploy_fingerprint.missing_nonce",
                "deploy_fingerprint",
                "nonce is the enroll's own correlation token; there is no default an absent one \
                 could safely read through",
                Input::json(without(&ordinary_body, "/nonce")),
                MALFORMED_FAULT,
            ),
            "reject",
        ),
    ];

    Suite {
        format: FORMAT,
        suite: "proto.update.deploy_fingerprint",
        generator: GENERATOR,
        surface: "the deploy_fingerprint frame body, read the way crate::payload bodies are",
        subject: "json",
        unknown_fields: "tolerated",
        signed: false,
        // Grown a `ts` side alongside `pwa/src/frame-body.ts`'s
        // `parseDeployFingerprint` — this
        // shape used to be a bare `serde_json::json!` at its one construction
        // site (`crates/tunneld/src/cardlink.rs`'s `fingerprint_frame`),
        // with nothing but a person reading both files to catch drift. It is
        // the exact string the operator compares by eye at the desk during
        // the key ceremony.
        sides: vec!["rust", "ts"],
        asymmetries: vec![],
        shapes,
        cases,
    }
}

// --------------------------------------------------------------- root_*

/// Argument lists where `serde_json` and `JSON.stringify` could drift: quote,
/// backslash, control characters, non-ASCII, bidi and zero-width characters,
/// shell-looking text and an empty element.
fn root_inner_inputs() -> Vec<(
    &'static str,
    &'static str,
    Vec<String>,
    &'static str,
    &'static str,
)> {
    let s = |items: &[&str]| items.iter().map(|i| i.to_string()).collect::<Vec<_>>();
    vec![
        (
            "ordinary",
            "rr-a1b2c3",
            s(&["apt-get", "install", "-y", "ollama"]),
            "/home/op/x",
            "the shape every other case in this file also exercises",
        ),
        (
            "awkward_characters",
            "rr-\"q\"\\z",
            s(&[
                "a b",
                "say \"hi\"",
                "back\\slash",
                "line\nbreak",
                "tab\there",
                "\u{1}ctl",
                "caf\u{e9}",
                "rtl\u{202e}override",
                "zero\u{200b}width",
                "$HOME",
                "${X}",
                "%h",
                "",
            ]),
            "/home/op/sp ace\"\\\n\t\u{1}\u{e9}\u{202e}\u{200b}$HOME/${X}/%h",
            "every character where the two JSON writers could differ, in every argv element and \
             the folder, with an empty element kept as an element",
        ),
        (
            "empty_argv",
            "rr-000000",
            vec![],
            "/",
            "an empty list stays an empty list, not an absent field",
        ),
    ]
}

fn root_inner_reconstructs(text: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    let (Some(action), Some(argv), Some(cwd), Some(request_id)) = (
        value.get("action").and_then(Value::as_str),
        value.get("argv").and_then(Value::as_array),
        value.get("cwd").and_then(Value::as_str),
        value.get("request_id").and_then(Value::as_str),
    ) else {
        return false;
    };
    let Some(argv) = argv
        .iter()
        .map(|a| a.as_str().map(str::to_string))
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    action == ROOT_INNER_ACTION && root_inner_string(request_id, &argv, cwd) == text
}

fn root_inner_suite() -> Suite {
    let mut shapes = BTreeMap::new();
    shapes.insert(
        "root_inner",
        ShapeInfo {
            kinds: vec![],
            note: "the canonical bytes an inner root-command signature covers",
        },
    );
    let mut cases: Vec<Case> = root_inner_inputs()
        .into_iter()
        .map(|(suffix, request_id, argv, cwd, note)| {
            with_ts(
                accept(
                    format!("root_inner.{suffix}"),
                    "root_inner",
                    note,
                    Input::text(root_inner_string(request_id, &argv, cwd)),
                ),
                "accept",
            )
        })
        .collect();
    cases.push(with_ts(
        reject(
            "root_inner.surplus_field",
            "root_inner",
            "a fifth field beyond the four the signature covers is not part of what gets signed",
            Input::text(
                json!({
                    "action": ROOT_INNER_ACTION,
                    "argv": ["true"],
                    "cwd": "/",
                    "request_id": "rr-1",
                    "a_field_neither_side_ever_signs": true,
                })
                .to_string(),
            ),
            "mismatch",
        ),
        "reject",
    ));
    cases.push(with_ts(
        reject(
            "root_inner.deploy_action",
            "root_inner",
            "the deploy inner action word never reads as a root command",
            Input::text(
                json!({
                    "action": DEPLOY_INNER_ACTION,
                    "argv": ["true"],
                    "cwd": "/",
                    "request_id": "rr-1",
                })
                .to_string(),
            ),
            "mismatch",
        ),
        "reject",
    ));
    Suite {
        format: FORMAT,
        suite: "proto.update.root_inner",
        generator: GENERATOR,
        surface: "the canonical byte string an inner root-command signature covers",
        subject: "text",
        unknown_fields: "rejected",
        signed: true,
        // The phone builds this string to sign an approval
        // (`rootInnerString`, `pwa/src/deploy-identity.ts`), and is held to
        // these bytes by `pwa/test/vectors.test.ts`.
        sides: vec!["rust", "ts"],
        asymmetries: vec![],
        shapes,
        cases,
    }
}

fn root_card_exemplar() -> RootCard {
    RootCard {
        request_id: "rr-a1b2c3".into(),
        model_id: Some("tunel-a1b2".into()),
        argv: vec![
            "apt-get".into(),
            "install".into(),
            "-y".into(),
            "ollama".into(),
        ],
        cwd: "/home/op/x".into(),
        requested_at: 1_700_000_000_000,
        expires_at: 1_700_000_900_000,
    }
}

fn root_card_suite() -> Suite {
    let mut shapes = BTreeMap::new();
    shapes.insert(
        "root_card",
        ShapeInfo {
            kinds: vec![ROOT_CARD],
            note: "a command a resident asked to run as root, offered to the phone",
        },
    );
    let full = serde_json::to_value(root_card_exemplar()).expect("a card serializes");
    let mut anonymous = root_card_exemplar();
    anonymous.model_id = None;
    let cases = vec![
        with_ts(
        accept(
            "root_card.named",
            "root_card",
            "a card naming the session that asked",
            Input::json(full.clone()),
        ),
            "accept",
        ),
        with_ts(
        accept(
            "root_card.unnamed",
            "root_card",
            "a card with no session named is read, so the phone can fall back to its generic title",
            Input::json(serde_json::to_value(&anonymous).expect("a card serializes")),
        ),
            "accept",
        ),
        with_ts(
        reject(
            "root_card.missing_argv",
            "root_card",
            "an absent command is not an empty one",
            Input::json(without(&full, "/argv")),
            MALFORMED_FAULT,
        ),
            "reject",
        ),
        with_ts(
        reject(
            "root_card.missing_expires_at",
            "root_card",
            "an absent expiry cannot default to the epoch",
            Input::json(without(&full, "/expires_at")),
            MALFORMED_FAULT,
        ),
            "reject",
        ),
    ];
    Suite {
        format: FORMAT,
        suite: "proto.update.root_card",
        generator: GENERATOR,
        surface: "the root_card frame body",
        subject: "json",
        unknown_fields: "tolerated",
        signed: false,
        sides: vec!["rust", "ts"],
        asymmetries: vec![],
        shapes,
        cases,
    }
}

fn root_result_suite() -> Suite {
    let mut shapes = BTreeMap::new();
    shapes.insert(
        "root_result",
        ShapeInfo {
            kinds: vec![ROOT_RESULT],
            note: "what became of a root request",
        },
    );
    let ran = RootResult {
        request_id: "rr-a1b2c3".into(),
        outcome: RootOutcome::Ran,
        exit_code: Some(0),
        message: String::new(),
    };
    let ran_body = serde_json::to_value(&ran).expect("a result serializes");
    let refused = RootResult {
        request_id: "rr-a1b2c3".into(),
        outcome: RootOutcome::Refused,
        exit_code: None,
        message: "a deploy is being installed".into(),
    };
    let running = RootResult {
        request_id: "rr-a1b2c3".into(),
        outcome: RootOutcome::Running,
        exit_code: None,
        message: String::new(),
    };
    let cases = vec![
        with_ts(
            accept(
                "root_result.running",
                "root_result",
                "an approved command that has started and not yet ended",
                Input::json(serde_json::to_value(&running).expect("a result serializes")),
            ),
            "accept",
        ),
        with_ts(
            accept(
                "root_result.ran",
                "root_result",
                "a command that ran, with its exit status",
                Input::json(ran_body.clone()),
            ),
            "accept",
        ),
        with_ts(
            accept(
                "root_result.refused",
                "root_result",
                "a refusal with no exit status and the updater's reason",
                Input::json(serde_json::to_value(&refused).expect("a result serializes")),
            ),
            "accept",
        ),
        with_ts(
            reject(
                "root_result.unknown_outcome",
                "root_result",
                "an outcome word outside the closed list is refused",
                Input::json(json!({"request_id": "rr-1", "outcome": "exploded"})),
                MALFORMED_FAULT,
            ),
            "reject",
        ),
        with_ts(
            reject(
                "root_result.missing_request_id",
                "root_result",
                "a result correlates with nothing without its request id",
                Input::json(without(&ran_body, "/request_id")),
                MALFORMED_FAULT,
            ),
            "reject",
        ),
    ];
    Suite {
        format: FORMAT,
        suite: "proto.update.root_result",
        generator: GENERATOR,
        surface: "the root_result frame body",
        subject: "json",
        unknown_fields: "tolerated",
        signed: false,
        sides: vec!["rust", "ts"],
        asymmetries: vec![],
        shapes,
        cases,
    }
}

fn suites() -> Vec<(&'static str, Suite)> {
    vec![
        ("deploy_card.json", deploy_card_suite()),
        ("deploy_result.json", deploy_result_suite()),
        ("deploy_link.json", deploy_link_suite()),
        ("deploy_inner.json", deploy_inner_suite()),
        (
            "deploy_response_envelope.json",
            deploy_response_envelope_suite(),
        ),
        ("deploy_fingerprint.json", deploy_fingerprint_suite()),
        ("root_inner.json", root_inner_suite()),
        ("root_card.json", root_card_suite()),
        ("root_result.json", root_result_suite()),
    ]
}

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

/// The drift gate: the checked-in files are exactly what the types generate
/// today, so a shape change shows up as a diff review actually sees rather
/// than silently stops matching a hand-maintained document.
#[test]
fn the_checked_in_update_vectors_are_what_the_types_generate() {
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

    let expected: std::collections::BTreeSet<&str> = built.iter().map(|(name, _)| *name).collect();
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
        "the checked-in update vectors no longer match the types:\n  {}\n\
         Regenerate with `TUNEL_UPDATE_VECTORS=1 cargo test -p proto --test update_vectors`, \
         then read the diff.",
        drifted.join("\n  "),
    );
}

/// Whether `text` is exactly what `deploy_inner_string` produces for the
/// `(request_id, bundle_sha256, serial)` triple encoded inside it — the
/// measurement a `deploy_inner` case's verdict makes, mirroring the way every
/// other shape here is measured by its own real parser rather than believed.
fn deploy_inner_reconstructs(text: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    let (Some(action), Some(bundle_sha256), Some(request_id), Some(serial)) = (
        value.get("action").and_then(Value::as_str),
        value.get("bundle_sha256").and_then(Value::as_str),
        value.get("request_id").and_then(Value::as_str),
        value.get("serial").and_then(Value::as_u64),
    ) else {
        return false;
    };
    action == DEPLOY_INNER_ACTION && deploy_inner_string(request_id, bundle_sha256, serial) == text
}

/// Every case's declared verdict is what the real parser actually does with
/// the bytes — measured, not just asserted into the file. Without this, a
/// file could claim a shape is refused while the type happily accepts it, and
/// nothing would ever notice.
#[test]
fn every_case_verdict_matches_what_the_real_parser_does() {
    for (name, suite) in suites() {
        for case in &suite.cases {
            let outcome = match case.shape {
                "deploy_card" => {
                    let body = case
                        .input
                        .json
                        .as_ref()
                        .expect("a deploy_card case carries json");
                    match DeployCard::from_body(body) {
                        Ok(_) => None,
                        Err(err) => Some(payload_fault(&err)),
                    }
                }
                "deploy_result" => {
                    let body = case
                        .input
                        .json
                        .as_ref()
                        .expect("a deploy_result case carries json");
                    match DeployResult::from_body(body) {
                        Ok(_) => None,
                        Err(err) => Some(payload_fault(&err)),
                    }
                }
                "deploy_fingerprint" => {
                    let body = case
                        .input
                        .json
                        .as_ref()
                        .expect("a deploy_fingerprint case carries json");
                    match DeployFingerprint::from_body(body) {
                        Ok(_) => None,
                        Err(err) => Some(payload_fault(&err)),
                    }
                }
                "updater_to_tun" => {
                    let body = case
                        .input
                        .json
                        .clone()
                        .expect("an updater_to_tun case carries json");
                    serde_json::from_value::<UpdaterToTun>(body)
                        .err()
                        .map(|_| "malformed")
                }
                "tun_to_updater" => {
                    let body = case
                        .input
                        .json
                        .clone()
                        .expect("a tun_to_updater case carries json");
                    serde_json::from_value::<TunToUpdater>(body)
                        .err()
                        .map(|_| "malformed")
                }
                "deploy_inner" => {
                    let text = case
                        .input
                        .text
                        .as_ref()
                        .expect("a deploy_inner case carries text");
                    if deploy_inner_reconstructs(text) {
                        None
                    } else {
                        Some("mismatch")
                    }
                }
                "deploy_response_envelope" => {
                    let body = case
                        .input
                        .json
                        .clone()
                        .expect("a deploy_response_envelope case carries json");
                    serde_json::from_value::<DeployResponseInner>(body)
                        .err()
                        .map(|_| "malformed")
                }
                "root_inner" => {
                    let text = case
                        .input
                        .text
                        .as_ref()
                        .expect("a root_inner case carries text");
                    if root_inner_reconstructs(text) {
                        None
                    } else {
                        Some("mismatch")
                    }
                }
                "root_card" => {
                    let body = case
                        .input
                        .json
                        .clone()
                        .expect("a root_card case carries json");
                    serde_json::from_value::<RootCard>(body)
                        .err()
                        .map(|_| "malformed")
                }
                "root_result" => {
                    let body = case
                        .input
                        .json
                        .clone()
                        .expect("a root_result case carries json");
                    serde_json::from_value::<RootResult>(body)
                        .err()
                        .map(|_| "malformed")
                }
                other => panic!("{name}: no probe wired for shape {other}"),
            };
            let want = &case.verdict["rust"];
            let got = match outcome {
                None => Verdict {
                    outcome: "accept",
                    fault: None,
                },
                Some(fault) => Verdict {
                    outcome: "reject",
                    fault: Some(fault),
                },
            };
            assert_eq!(
                got, *want,
                "{name}: {} declared {want:?} but the parser said {got:?}",
                case.id,
            );
        }
    }
}

/// A value round-trips without changing: what parses out of an exemplar's
/// bytes and gets re-serialized is identical to what went in, not merely
/// readable. For the `text`-subject `deploy_inner` cases, "round trip" is
/// parse-as-JSON-then-reserialize, which checks the checked-in bytes are
/// already minimal canonical JSON with nothing `serde_json::Value` would
/// write differently.
#[test]
fn every_accepted_exemplar_round_trips() {
    for (name, suite) in suites() {
        for case in &suite.cases {
            if case.verdict["rust"].outcome != "accept" {
                continue;
            }
            let round_tripped = match case.shape {
                "deploy_card" => Input::json(
                    serde_json::to_value(
                        DeployCard::from_body(case.input.json.as_ref().expect("json case"))
                            .expect("declared accept"),
                    )
                    .expect("re-serializes"),
                ),
                "deploy_result" => Input::json(
                    serde_json::to_value(
                        DeployResult::from_body(case.input.json.as_ref().expect("json case"))
                            .expect("declared accept"),
                    )
                    .expect("re-serializes"),
                ),
                "deploy_fingerprint" => Input::json(
                    serde_json::to_value(
                        DeployFingerprint::from_body(case.input.json.as_ref().expect("json case"))
                            .expect("declared accept"),
                    )
                    .expect("re-serializes"),
                ),
                "updater_to_tun" => Input::json(
                    serde_json::to_value(
                        serde_json::from_value::<UpdaterToTun>(
                            case.input.json.clone().expect("json case"),
                        )
                        .expect("declared accept"),
                    )
                    .expect("re-serializes"),
                ),
                "tun_to_updater" => Input::json(
                    serde_json::to_value(
                        serde_json::from_value::<TunToUpdater>(
                            case.input.json.clone().expect("json case"),
                        )
                        .expect("declared accept"),
                    )
                    .expect("re-serializes"),
                ),
                "root_card" => Input::json(
                    serde_json::to_value(
                        serde_json::from_value::<RootCard>(
                            case.input.json.clone().expect("json case"),
                        )
                        .expect("declared accept"),
                    )
                    .expect("re-serializes"),
                ),
                "root_result" => Input::json(
                    serde_json::to_value(
                        serde_json::from_value::<RootResult>(
                            case.input.json.clone().expect("json case"),
                        )
                        .expect("declared accept"),
                    )
                    .expect("re-serializes"),
                ),
                "deploy_inner" | "root_inner" => {
                    let text = case.input.text.as_ref().expect("text case");
                    let value: Value =
                        serde_json::from_str(text).expect("declared accept parses as json");
                    Input::text(value.to_string())
                }
                "deploy_response_envelope" => Input::json(
                    serde_json::to_value(
                        serde_json::from_value::<DeployResponseInner>(
                            case.input.json.clone().expect("json case"),
                        )
                        .expect("declared accept"),
                    )
                    .expect("re-serializes"),
                ),
                other => panic!("{name}: no round-trip wired for shape {other}"),
            };
            assert_eq!(
                round_tripped, case.input,
                "{name}: {} does not round-trip byte-for-byte",
                case.id,
            );
        }
    }
}

/// Every shape this file declares carries at least one case that is refused,
/// so the set is not a document that only ever says yes.
#[test]
fn every_payload_shape_carries_a_reject_case() {
    for (name, suite) in suites() {
        for shape in suite.shapes.keys() {
            if !matches!(
                *shape,
                "deploy_card" | "deploy_result" | "deploy_fingerprint"
            ) {
                // The card.sock link shapes have no ServerPayload::check of
                // their own to exercise here, and deploy_inner has no
                // malformed exemplar in this file — see the module doc
                // comment on why the mechanical mutation walk vectors.rs
                // performs is not reproduced in this file.
                continue;
            }
            let has_reject = suite
                .cases
                .iter()
                .any(|c| c.shape == *shape && c.verdict["rust"].outcome == "reject");
            assert!(has_reject, "{name}: {shape} has nothing it refuses");
        }
    }
}

// ------------------------------------------------------- deploy_inner_string

/// The canonical byte string a deploy's inner signature covers, pinned to a
/// literal. A phone building the same JSON with the same field values and the
/// keys in the documented order must produce exactly this.
#[test]
fn deploy_inner_string_is_a_fixed_canonical_form() {
    let got = deploy_inner_string(
        "dr-a1b2c3",
        "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
        42,
    );
    assert_eq!(
        got,
        r#"{"action":"tunel.deploy.inner/1","bundle_sha256":"9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08","request_id":"dr-a1b2c3","serial":42}"#,
    );
}

/// A different `(request_id, bundle_sha256, serial)` triple is a different
/// canonical string, so the function actually reads its arguments rather than
/// returning a constant.
#[test]
fn deploy_inner_string_changes_when_its_inputs_do() {
    let a = deploy_inner_string("dr-a1b2c3", "aaaa", 1);
    let b = deploy_inner_string("dr-d4e5f6", "aaaa", 1);
    let c = deploy_inner_string("dr-a1b2c3", "bbbb", 1);
    let d = deploy_inner_string("dr-a1b2c3", "aaaa", 2);
    assert_ne!(a, b);
    assert_ne!(a, c);
    assert_ne!(a, d);
}

// --------------------------------------------------------- frame-kind words

/// The channel, the six frame-kind constants, and the inner signature's
/// namespaced action word are exactly the wire words a later task's handlers
/// and the phone's own parser have to agree on; pinned here so a rename
/// anywhere is a failing test rather than a silent drift.
#[test]
fn the_channel_and_frame_kind_words_are_pinned() {
    assert_eq!(UPDATE, "update");
    assert_eq!(DEPLOY_CARD, "deploy_card");
    assert_eq!(DEPLOY_RESULT, "deploy_result");
    assert_eq!(DEPLOY_FINGERPRINT, "deploy_fingerprint");
    assert_eq!(DEPLOY_RESPONSE, "deploy_response");
    assert_eq!(DEPLOY_ENROLL, "deploy_enroll");
    assert_eq!(DEPLOY_COMMIT, "deploy_commit");
    assert_eq!(DEPLOY_INNER_ACTION, "tunel.deploy.inner/1");
}

/// The closed set of outcome words, pinned both ways: a match with no
/// catch-all arm fails to compile when a variant is added, and the wire
/// words are the snake_case names the phone reads.
#[test]
fn outcome_words_are_closed_and_snake_case() {
    for (o, word) in [
        (DeployOutcome::Installed, "installed"),
        (DeployOutcome::Refused, "refused"),
        (DeployOutcome::RolledBack, "rolled_back"),
        (DeployOutcome::AwaitingCommit, "awaiting_commit"),
        (DeployOutcome::RollbackFailed, "rollback_failed"),
        (DeployOutcome::Withdrawn, "withdrawn"),
    ] {
        match o {
            DeployOutcome::Installed
            | DeployOutcome::Refused
            | DeployOutcome::RolledBack
            | DeployOutcome::AwaitingCommit
            | DeployOutcome::RollbackFailed
            | DeployOutcome::Withdrawn => {}
        }
        assert_eq!(serde_json::to_value(o).unwrap(), json!(word));
        assert_eq!(
            serde_json::from_value::<DeployOutcome>(json!(word)).unwrap(),
            o
        );
    }
}

/// Older shapes parse, and a default is omitted so existing bytes do not move.
#[test]
fn new_optional_fields_default_and_are_omitted() {
    let card = card_without_claims().to_body();
    for k in ["watchdog", "previous_rollback_failed"] {
        assert!(card.get(k).is_none(), "{k} serialised while false");
    }
    let back: DeployCard = serde_json::from_value(card).unwrap();
    assert!(!back.watchdog && !back.previous_rollback_failed);
    let result = result_installed().to_body();
    for k in ["candidate_build", "reason", "outstanding_rollback_failure"] {
        assert!(result.get(k).is_none(), "{k} serialised while default");
    }
    let back: DeployResult = serde_json::from_value(result).unwrap();
    assert!(back.reason.is_none() && !back.outstanding_rollback_failure);
}

// ------------------------------------------------------ root request types

#[test]
fn root_inner_string_is_a_fixed_canonical_form() {
    let argv: Vec<String> = ["apt-get", "install", "-y", "ollama"]
        .iter()
        .map(|a| a.to_string())
        .collect();
    assert_eq!(
        root_inner_string("rr-a1b2c3", &argv, "/home/op/x"),
        r#"{"action":"tunel.root.inner/1","argv":["apt-get","install","-y","ollama"],"cwd":"/home/op/x","request_id":"rr-a1b2c3"}"#,
    );
}

#[test]
fn a_root_inner_string_never_equals_a_deploy_one_for_the_same_id() {
    let root = root_inner_string("same-id", &[], "/");
    let deploy = deploy_inner_string("same-id", "aaaa", 1);
    assert_ne!(root, deploy);
    assert!(!root.contains(DEPLOY_INNER_ACTION));
    assert!(!deploy.contains(ROOT_INNER_ACTION));
}

#[test]
fn root_inner_string_reads_all_of_its_inputs() {
    let a = vec!["x".to_string()];
    let base = root_inner_string("r", &a, "/");
    assert_ne!(base, root_inner_string("s", &a, "/"));
    assert_ne!(base, root_inner_string("r", &["y".to_string()], "/"));
    assert_ne!(base, root_inner_string("r", &a, "/tmp"));
    // Splitting or joining elements is a different command.
    assert_ne!(
        root_inner_string("r", &["a b".to_string()], "/"),
        root_inner_string("r", &["a".to_string(), "b".to_string()], "/"),
    );
}

#[test]
fn root_words_are_pinned() {
    assert_eq!(ROOT_CARD, "root_card");
    assert_eq!(ROOT_RESULT, "root_result");
    assert_eq!(ROOT_INNER_ACTION, "tunel.root.inner/1");
    const _: () = assert!(ROOT_CARD_MAX_BYTES < proto::frame::MAX_FRAME_BYTES);
}

#[test]
fn root_outcome_words_are_closed_and_snake_case() {
    for (o, word) in [
        (RootOutcome::Ran, "ran"),
        (RootOutcome::Declined, "declined"),
        (RootOutcome::Expired, "expired"),
        (RootOutcome::Withdrawn, "withdrawn"),
        (RootOutcome::Refused, "refused"),
        (RootOutcome::Running, "running"),
    ] {
        match o {
            RootOutcome::Running
            | RootOutcome::Ran
            | RootOutcome::Declined
            | RootOutcome::Expired
            | RootOutcome::Withdrawn
            | RootOutcome::Refused => {}
        }
        assert_eq!(serde_json::to_value(o).unwrap(), json!(word));
        assert_eq!(
            serde_json::from_value::<RootOutcome>(json!(word)).unwrap(),
            o
        );
    }
}

#[test]
fn root_frames_round_trip_on_the_card_link() {
    let card = UpdaterToTun::RootCard(root_card_exemplar());
    let v = serde_json::to_value(&card).unwrap();
    assert_eq!(v["op"], "root_card");
    assert_eq!(serde_json::from_value::<UpdaterToTun>(v).unwrap(), card);

    let result = UpdaterToTun::RootResult(RootResult {
        request_id: "rr-1".into(),
        outcome: RootOutcome::Declined,
        exit_code: None,
        message: String::new(),
    });
    let v = serde_json::to_value(&result).unwrap();
    assert_eq!(v["op"], "root_result");
    assert_eq!(serde_json::from_value::<UpdaterToTun>(v).unwrap(), result);

    let response = TunToUpdater::RootResponse {
        device_id: "dev-1".into(),
        payload: json!({"payload": "{}", "sig": "00"}),
    };
    let v = serde_json::to_value(&response).unwrap();
    assert_eq!(v["op"], "root_response");
    assert_eq!(serde_json::from_value::<TunToUpdater>(v).unwrap(), response);
}

#[test]
fn a_root_card_has_a_serialized_ceiling() {
    let card = root_card_exemplar();
    assert!(card.fits());
    let mut big = card;
    big.argv = vec!["x".repeat(ROOT_CARD_MAX_BYTES)];
    assert!(!big.fits());
}
