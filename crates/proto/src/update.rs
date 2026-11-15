//! The wire types for a phone-approved software deploy.
//!
//! A root-owned updater daemon stages a build into quarantine, computes its
//! SHA-256, and offers it to the phone as a card. The phone's tap signs
//! exactly the bytes that identify *which* staged build it is approving — the
//! hash, a request id, and a serial — and nothing else travels under that
//! signature. Everything else on [`DeployCard`] (a claimed commit, a claimed
//! summary, a display hash) is what whoever staged the build *says* about it,
//! never a fact the tap attests to. That is the shape [`DeployCard`]'s
//! `claimed_*` fields are named to admit, and it is why
//! [`deploy_inner_string`] exists at all: the signed bytes are four fields
//! wide, built the same way on both ends of the link, and nothing a caller
//! adds to the card can widen what a signature over them means.
//!
//! ## Two links, not one
//!
//! This module types two different things that happen to share a module
//! because they share a feature:
//!
//! * **The `update` channel** — [`UPDATE`] and the six frame-kind constants —
//!   is what `tunneld` carries to and from the phone, on the same footing as
//!   `control` and `trace/<model_id>`. `deploy_card`, `deploy_result` and
//!   `deploy_fingerprint` travel server→phone; `deploy_response`,
//!   `deploy_enroll` and `deploy_commit` travel phone→server.
//! * **The card.sock protocol** — [`UpdaterToTun`] and [`TunToUpdater`] — is
//!   the internal link between `tunneld` and the updater daemon, the same
//!   shape [`crate::link::CpToTun`] and [`crate::link::TunToCp`] are for the
//!   control plane. It is unauthenticated and lenient for the same reason
//!   those are: neither side is the only enforcer, and an additive field must
//!   not need a version bump on this hop either.
//!
//! [`DeployCard`], [`DeployResult`] and [`DeployFingerprint`] are read the way
//! [`crate::payload::FileListing`] and [`crate::payload::FileWindow`] are —
//! above rejoin, absent tolerated except where absence leaves the frame
//! unusable, present-but-wrong-type refused. See `crates/proto/src/payload.rs`
//! for the fuller statement of that rule; it is not repeated here.

use crate::payload::{absent_or_typed, non_empty, PayloadError, ServerPayload};
use serde::{Deserialize, Serialize};

/// The channel `deploy_card`, `deploy_result`, `deploy_fingerprint`,
/// `deploy_response`, `deploy_enroll` and `deploy_commit` ride, on the same
/// footing as `control` and `trace/<model_id>`.
pub const UPDATE: &str = "update";

// ---------------------------------------------------------- frame kinds

/// server→phone: a build is staged and waiting on a tap.
pub const DEPLOY_CARD: &str = "deploy_card";
/// server→phone: what happened to an install the phone approved.
pub const DEPLOY_RESULT: &str = "deploy_result";
/// server→phone: the updater's own identity, for the phone to enroll against.
pub const DEPLOY_FINGERPRINT: &str = "deploy_fingerprint";
/// phone→server: the tap's answer to a card.
pub const DEPLOY_RESPONSE: &str = "deploy_response";
/// phone→server: register a device's deploy-signing key.
pub const DEPLOY_ENROLL: &str = "deploy_enroll";
/// phone→server: confirm that the new build works. Sent automatically by any
/// enrolled device running the candidate app, once it is connected to the
/// restarted daemons; `tunneld` forwards it to the updater as
/// [`TunToUpdater::Commit`], stamped with the session's device id, and the
/// updater's watchdog handles it.
pub const DEPLOY_COMMIT: &str = "deploy_commit";

/// server→phone: a resident asked to run one command as root.
pub const ROOT_CARD: &str = "root_card";
/// server→phone: what became of a root request.
pub const ROOT_RESULT: &str = "root_result";

// -------------------------------------------------------------- DeployCard

/// One thing a staged build will replace, and how large the replacement is.
///
/// Both fields required: a target list is shown to the operator as the whole
/// account of what a tap authorizes touching, and a row missing its own size
/// is not a smaller claim, it is a gap in that account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployTarget {
    pub name: String,
    pub bytes: u64,
}

/// A build staged in quarantine, offered to the phone as something to
/// approve.
///
/// `request_id`, `bundle_sha256` and `serial` are the load-bearing fields:
/// they are the only three that [`deploy_inner_string`] binds a signature to,
/// and required here for the reason [`crate::payload::FileWindow::offset`]
/// is — nothing predates a field of a type invented this round, so there is
/// no leniency to extend. `targets` is required with
/// [`crate::payload::Activity::models`]'s reasoning: a card is the operator's
/// whole account of what a tap authorizes touching, and a card missing one
/// row silently is a narrower account than the one that gets signed for.
///
/// `claimed_commit` and `claimed_summary` are named for what they are: text
/// supplied by whichever process staged the build, carried for display and
/// never covered by the signature. A device that reads either as verified
/// fact is trusting a claim the tap did not bind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployCard {
    /// Correlates a tap's answer and a later commit with this card. Single
    /// use: the same value must not be honoured against a second tap.
    pub request_id: String,
    /// The staged bundle's SHA-256, hex-encoded. The fact a signature over
    /// [`deploy_inner_string`] actually attests to.
    pub bundle_sha256: String,
    /// A short, human-legible form of the hash, for display only. Not what
    /// the signature covers.
    pub short_hash: String,
    /// Which staging attempt this is, so a stale card cannot be committed
    /// once a newer one has superseded it.
    pub serial: u64,
    pub targets: Vec<DeployTarget>,
    /// When quarantine finished staging this build, ms since the epoch.
    pub staged_at: u64,
    /// When this card stops being answerable, ms since the epoch.
    pub expires_at: u64,
    /// Where the build came from — a build pipeline's own account of itself,
    /// for display. Not a claim the signature covers.
    pub provenance: String,
    /// The commit the staging process says this build was built from, when it
    /// said one. A claim, not a verified fact — see this module's doc
    /// comment.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub claimed_commit: Option<String>,
    /// A one-line description the staging process offered, when it offered
    /// one. The same caveat as `claimed_commit`.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub claimed_summary: Option<String>,
    /// True when the updater will run this install under its watchdog, so the
    /// build must be committed from a phone or it is rolled back. Absent
    /// reads as false, and false is omitted, so a card from an updater that
    /// predates the field is byte-identical.
    #[serde(default, skip_serializing_if = "is_false")]
    pub watchdog: bool,
    /// True when the previous install ended in a rollback that itself
    /// failed, and nothing has cleared that since. Absent reads as false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub previous_rollback_failed: bool,
}

/// `skip_serializing_if` for the booleans that default to false.
fn is_false(b: &bool) -> bool {
    !*b
}

impl ServerPayload for DeployCard {
    const KINDS: &'static [&'static str] = &[DEPLOY_CARD];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("request_id", &self.request_id)?;
        non_empty("bundle_sha256", &self.bundle_sha256)?;
        if !is_lowercase_sha256_hex(&self.bundle_sha256) {
            return Err(PayloadError::Invalid {
                field: "bundle_sha256",
                want: "64 lowercase hex characters",
            });
        }
        Ok(())
    }
}

/// Whether `s` is exactly the shape a SHA-256 digest's hex encoding is: 64
/// characters, each `0`-`9` or `a`-`f`. Checked here rather than left to
/// whatever reads `bundle_sha256` later, because a card is the thing an
/// operator's tap is shown as the whole account of what it authorizes — a
/// hash of the wrong length is not a smaller version of that account, it is
/// one this crate should have refused to hand to a device at all. Uppercase
/// is refused rather than folded: two spellings of the same digest is two
/// strings that must be compared case-insensitively everywhere the hash is
/// matched against quarantine's own record of it, and this ends that before
/// it starts.
fn is_lowercase_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

// ------------------------------------------------------------ DeployResult

/// What became of an install the phone approved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployOutcome {
    Installed,
    Refused,
    RolledBack,
    /// The new build is running under the watchdog and waits for a commit.
    AwaitingCommit,
    /// A rollback was attempted and did not restore the previous build.
    RollbackFailed,
    /// The staged build this request named is gone without being installed
    /// (cancelled, or past its expiry). A phone takes it as ending that
    /// card and draws nothing for it.
    Withdrawn,
}

/// The answer to a committed deploy: which request, which staging attempt,
/// what happened, and a line describing it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployResult {
    /// The card this answers. Required and checked non-empty, with
    /// [`crate::payload::ApprovalAck::request_id`]'s reasoning: a device that
    /// sent none gets none back, and one that cannot correlate correlates
    /// with nothing.
    pub request_id: String,
    pub serial: u64,
    pub outcome: DeployOutcome,
    /// Open text describing the outcome. Leniency here costs nothing: unlike
    /// `outcome`, nothing downstream branches on its bytes.
    #[serde(default)]
    pub message: String,
    /// The build id the install was carrying, when the updater said one.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub candidate_build: Option<String>,
    /// Why a `rolled_back` outcome happened: `no_device_reached` or
    /// `install_failed`. Open text on the wire, like `message`, so a newer
    /// word does not make the whole result unreadable.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub reason: Option<String>,
    /// True when an earlier rollback failure is still outstanding. Absent
    /// reads as false, and false is omitted.
    #[serde(default, skip_serializing_if = "is_false")]
    pub outstanding_rollback_failure: bool,
}

impl ServerPayload for DeployResult {
    const KINDS: &'static [&'static str] = &[DEPLOY_RESULT];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("request_id", &self.request_id)
    }
}

// ------------------------------------------------------- DeployFingerprint

/// The `deploy_fingerprint` frame body `tunneld` actually sends — see
/// `crates/tunneld/src/cardlink.rs`'s `fingerprint_frame`, which builds one of
/// these and serializes it rather than assembling the object by hand.
///
/// Narrower than the card.sock [`UpdaterToTun::Fingerprint`] variant it is
/// built from: no `device_id`, because this rides a `Direct` frame already
/// addressed to one device's own socket, and repeating the address inside the
/// body would be a second source of truth for who it was sent to.
///
/// This is the exact string the operator compares by eye at the desk during
/// the key ceremony, which is why it gets a typed struct and a conformance
/// vector at all — a plain `serde_json::json!` at the construction site was
/// the only statement of this shape until now, the same gap every other type
/// in this module was built to close.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployFingerprint {
    pub fingerprint: String,
    pub nonce: String,
}

impl ServerPayload for DeployFingerprint {
    const KINDS: &'static [&'static str] = &[DEPLOY_FINGERPRINT];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("fingerprint", &self.fingerprint)?;
        non_empty("nonce", &self.nonce)
    }
}

// --------------------------------------------------------- card.sock link

/// The updater daemon speaking to `tunneld`, on card.sock. The internal-link
/// sibling of [`crate::link::CpToTun`]: unauthenticated, and lenient for the
/// same reason.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum UpdaterToTun {
    Card(DeployCard),
    Result(DeployResult),
    /// The updater's own identity, for a phone that has not yet enrolled a
    /// deploy-signing key against it.
    ///
    /// `nonce` is the enroll's own token, echoed back. The phone's
    /// direct-answer correlation path matches strictly by nonce and silently
    /// drops what it cannot correlate — a fingerprint without one would be
    /// undeliverable by construction, not merely unmatched.
    Fingerprint {
        device_id: String,
        fingerprint: String,
        nonce: String,
    },
    /// A resident's request to run one command as root, for the phone to
    /// approve or decline.
    RootCard(RootCard),
    /// What became of a root request.
    RootResult(RootResult),
}

/// `tunneld` speaking to the updater daemon, on card.sock. The internal-link
/// sibling of [`crate::link::TunToCp`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TunToUpdater {
    /// A `root_response` frame, forwarded whole for the updater to verify the
    /// inner signature itself, for the reason [`TunToUpdater::Response`]
    /// gives. `device_id` comes from the session, never the frame body.
    RootResponse {
        device_id: String,
        payload: serde_json::Value,
    },
    /// A `deploy_response` frame, forwarded whole.
    ///
    /// `payload` is the entire verified outer payload `tunneld` received —
    /// not narrowed to any one field — because the updater re-parses it and
    /// verifies the *inner* signature over [`deploy_inner_string`] itself;
    /// narrowing here would make `tunneld` the thing deciding what that inner
    /// verification is allowed to see.
    Response {
        /// Taken from the session that sent the frame, never from the frame
        /// body — the rule [`crate::link::TunToCp::TailRequest`] states, for
        /// the same reason: a body that could name the device would let one
        /// enrolled phone answer on another's behalf.
        device_id: String,
        payload: serde_json::Value,
    },
    /// A `deploy_enroll` frame: register this device's deploy-signing public
    /// key.
    Enroll {
        device_id: String,
        deploy_pub: String,
        nonce: String,
    },
    /// A `deploy_commit` frame: a device confirms a build that is running
    /// under the watchdog. Any enrolled device running the candidate app
    /// sends it automatically, with no tap; `tunneld` forwards it here
    /// stamped with the session's device id, never one from the frame body;
    /// the updater's watchdog handles it, accepting it only while that
    /// install awaits a commit. Unsigned.
    Commit {
        device_id: String,
        request_id: String,
    },
}

/// The shape of [`TunToUpdater::Response::payload`], once the outer
/// signature has been verified and its bytes handed to the updater daemon
/// for its own, independent re-parse. Nothing upstream fixed this shape
/// before `crates/tunel-updated/src/verify.rs` needed one, so it is
/// pinned here — matching the design proposal's approval payload plus one
/// field for the inner signature itself, which has to travel somewhere and
/// is not part of what it signs:
///
/// ```json
/// {
///   "action": "deploy",
///   "request_id": "<32 lowercase hex characters>",
///   "bundle_sha256": "<64 lowercase hex characters>",
///   "serial": 3,
///   "deploy_sig": "<base64 ed25519 signature, standard alphabet, with padding>"
/// }
/// ```
///
/// **Not itself the bytes an inner signature covers.** That is
/// [`deploy_inner_string`]'s job, reconstructed by a verifier from its own
/// records, never from this struct's fields — see that function's doc
/// comment for why reading the three claimed values back out of a *parsed*
/// `DeployResponseInner` to feed into it would defeat the whole design.
/// `action`, `request_id` and `bundle_sha256` exist here only so the phone
/// can show the operator what it is about to sign, and so a verifier can
/// check a claim against its own state before trusting a signature that was
/// never asked to cover the claim in the first place.
///
/// `deploy_sig` is base64, standard alphabet, **with padding** — the same
/// encoding [`crate::identity::signed_body`] uses for its own `sig` field —
/// decoding to exactly 64 bytes, an ed25519 signature.
///
/// This type states the *shape* only: field names and JSON types. It does
/// not itself enforce the hex-length, action-word or signature checks
/// `crates/tunel-updated/src/verify.rs::verify_deploy` applies — that
/// function does not construct or consume this type; the type was added
/// after it (see this module's own doc comment on why `proto` does not
/// depend on `tunel-updated`, and the reverse dependency is what would be
/// needed to share this type there directly); it exists so the shape is
/// written down once, checked against a conformance vector
/// (`crates/proto/tests/vectors/proto-update/deploy_response_envelope.json`)
/// the same way every other shape in this crate is, for whichever task next
/// builds the phone side or refactors the updater to parse through it.
///
/// Unknown fields are **tolerated**, not rejected — unlike
/// [`deploy_inner_string`]'s signed bytes, this envelope is not itself what a
/// signature covers, so a field a later version adds costs nothing to accept
/// and ignore, the same reasoning [`crate::payload`] bodies and
/// [`crate::link`]'s internal-link enums are held to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployResponseInner {
    pub action: String,
    pub request_id: String,
    pub bundle_sha256: String,
    pub serial: u64,
    pub deploy_sig: String,
}

// ---------------------------------------------------------- inner signing

/// The `action` word inside [`deploy_inner_string`]'s canonical form.
///
/// **Deliberately not `DEPLOY_COMMIT` and not the literal `"deploy_commit"`
/// reused inline.** The outer signed actions in [`crate::action`] sign
/// `payload.to_string()` over a JSON object tagged `#[serde(tag = "action")]`
/// — the identical construction: same key name, same canonicalization, same
/// signing curve. Nothing collides today because no `SignedAction` variant
/// exists for a deploy. But `DEPLOY_COMMIT` is a phone→server frame kind, and
/// this repo signature-verifies authority-bearing phone→server frames, so a
/// later `SignedAction::DeployCommit { bundle_sha256, request_id, serial }`
/// would produce byte-identical signing input to this function's if this
/// function used the same word. That would leave nothing but key management
/// telling the outer signed-action scheme and the inner deploy-key scheme
/// apart — and unlike a naming collision caught by a compiler, a signature
/// namespace collision is invisible until it is exploited, and unfixable
/// after a phone has enrolled a deploy key against the old bytes. The literal
/// carries its own version so that widening what it authorizes later — a
/// second inner action, say — is a new constant rather than a reused one.
pub const DEPLOY_INNER_ACTION: &str = "tunel.deploy.inner/1";

/// The canonical byte string a deploy's inner signature covers: exactly
/// `request_id`, `bundle_sha256` and `serial`, nothing else.
///
/// Built by constructing a [`serde_json::Value`] and serializing it rather
/// than by hand-formatting a string, so that each field's own escaping is
/// `serde_json`'s problem and not this function's. `serde_json::Map` in this
/// workspace is a `BTreeMap` — no crate here enables the `preserve_order`
/// feature — so the serialized key order is always exactly alphabetical:
/// `action`, `bundle_sha256`, `request_id`, `serial`. That is a property of
/// this function's *output*, not a choice this function's *source* makes, and
/// it is why the phone side cannot rely on the same guarantee: a JavaScript
/// object preserves insertion order, so **the phone must build the object
/// with keys written in this exact order** — `action`, `bundle_sha256`,
/// `request_id`, `serial` — for `JSON.stringify` to produce the same bytes
/// this function does. A phone that assembled the object in a different field
/// order would sign bytes this function never emits, and the updater's
/// independent reconstruction would never match them.
///
/// `action` is the fixed [`DEPLOY_INNER_ACTION`] literal: the inner signature
/// is over a commitment to this one action, in its own namespace separate
/// from the outer signed actions — see that constant's doc comment for why
/// the separation is load-bearing rather than decorative.
///
/// **The invariant the whole feature rests on: the verifying side must
/// reconstruct this string from its own staging record, never from the three
/// values as the device sent them.** The updater already knows which
/// `request_id`, `bundle_sha256` and `serial` it staged into quarantine
/// before it ever showed the phone a card; that is the only copy of those
/// values a signature check may read from. An implementer who instead pulls
/// `request_id`/`bundle_sha256`/`serial` out of the forwarded
/// [`TunToUpdater::Response`] payload and feeds *those* back into this
/// function gets a signature that verifies over whatever the device claimed —
/// every test in this crate still green, and the binding to what is actually
/// sitting in quarantine silently gone. The device's copy of the three values
/// exists only so the phone can show the operator what it is about to sign;
/// it is not a source of truth for anything the updater checks against.
///
/// This inner layer is only as strong as the key it is checked against, which
/// is why **`deploy_enroll` must itself be signed by the device's own
/// identity key** — the same session-signing key [`crate::action`]'s
/// `SignedAction`s use, verified the same way at the same boundary. A
/// `deploy_pub` registered from an unsigned or wrongly-verified
/// `deploy_enroll` is a key nothing ties to an enrolled device, and the inner
/// signature this function's bytes go under would then attest to nothing
/// more than "someone possessing some key agreed" — the second key layer
/// buying no more than the first already did.
pub fn deploy_inner_string(request_id: &str, bundle_sha256: &str, serial: u64) -> String {
    serde_json::json!({
        "action": DEPLOY_INNER_ACTION,
        "bundle_sha256": bundle_sha256,
        "request_id": request_id,
        "serial": serial,
    })
    .to_string()
}

// ---------------------------------------------------------------- root

/// The `action` word inside [`root_inner_string`]'s canonical form. Distinct
/// from [`DEPLOY_INNER_ACTION`], so a signature made for a deploy can never
/// read as one for a root command, nor the reverse.
pub const ROOT_INNER_ACTION: &str = "tunel.root.inner/1";

/// The ceiling on a serialized [`RootCard`]: what the phone is shown is the
/// whole command, so a command too long to show whole is refused rather than
/// shortened. Well inside [`crate::frame::MAX_FRAME_BYTES`] with room for the
/// envelope.
pub const ROOT_CARD_MAX_BYTES: usize = 16 * 1024;

/// The canonical bytes a root approval's inner signature covers: the request
/// id, the argument list and the folder, under [`ROOT_INNER_ACTION`]. Built
/// with keys in alphabetical order through `serde_json`, like
/// [`deploy_inner_string`], so the phone can write the same bytes. A verifier
/// builds this from its own record of the request, never from what the phone
/// sent.
pub fn root_inner_string(request_id: &str, argv: &[String], cwd: &str) -> String {
    serde_json::json!({
        "action": ROOT_INNER_ACTION,
        "argv": argv,
        "cwd": cwd,
        "request_id": request_id,
    })
    .to_string()
}

/// One command a resident asked to run as root. The argument list is exactly
/// what runs and exactly what the phone shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootCard {
    pub request_id: String,
    /// The session that asked, when the updater could tell. The phone names
    /// the session from this and falls back to a generic title without it.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub model_id: Option<String>,
    pub argv: Vec<String>,
    pub cwd: String,
    pub requested_at: u64,
    pub expires_at: u64,
}

impl RootCard {
    /// Whether the serialized card is within [`ROOT_CARD_MAX_BYTES`].
    pub fn fits(&self) -> bool {
        serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() <= ROOT_CARD_MAX_BYTES)
    }
}

/// What became of a root request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootOutcome {
    /// Not an ending: the approval was taken and the command has started.
    /// Published the moment the updater commits to the run, and replayed to
    /// a new card connection for as long as the command runs, so a phone
    /// that reloads reads "running" rather than a card it can approve again.
    /// One of the other outcomes always follows for the same request.
    Running,
    Ran,
    Declined,
    Expired,
    Withdrawn,
    Refused,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootResult {
    pub request_id: String,
    pub outcome: RootOutcome,
    /// The command's exit status, when it ran.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub exit_code: Option<i32>,
    /// Open text, as [`DeployResult::message`] is.
    #[serde(default)]
    pub message: String,
}
