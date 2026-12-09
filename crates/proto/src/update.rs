//! The wire types for a phone-approved software deploy.
//!
//! A root-owned updater daemon stages a build into quarantine, computes its
//! SHA-256, and offers it to the phone as a card. The phone's approval signs
//! only the values that identify *which* staged build it approves: the hash,
//! a request id and a serial. Everything else on [`DeployCard`] (a claimed
//! commit, a claimed summary, a display hash) is what the staging process
//! states about the build, and the signature does not cover it. The
//! `claimed_*` field names say so. [`deploy_inner_string`] exists for the same
//! reason: the signed bytes have four fields, are built the same way on both
//! ends of the link, and nothing a caller adds to the card changes what a
//! signature over them covers.
//!
//! ## Two links
//!
//! This module types two links that share a module because they serve one
//! feature:
//!
//! * **The `update` channel** ([`UPDATE`] and the frame-kind constants) is
//!   carried by `tunneld` to and from the phone, like `control` and
//!   `trace/<model_id>`. `deploy_card`, `deploy_result` and
//!   `deploy_fingerprint` go from server to phone. `deploy_response`,
//!   `deploy_enroll` and `deploy_commit` go from phone to server.
//! * **The card.sock protocol** ([`UpdaterToTun`] and [`TunToUpdater`]) is
//!   the internal link between `tunneld` and the updater daemon, as
//!   [`crate::link::CpToTun`] and [`crate::link::TunToCp`] are for the control
//!   plane. It is unauthenticated and ignores unknown fields for the same
//!   reason those are: neither side is the only enforcer, and an added field
//!   must not need a version bump on this hop.
//!
//! [`DeployCard`], [`DeployResult`] and [`DeployFingerprint`] are parsed by
//! the rule [`crate::payload::FileListing`] and [`crate::payload::FileWindow`]
//! follow: after rejoin, an absent field is accepted unless its absence leaves
//! the frame unusable, and a present field of the wrong type is refused.
//! `crates/proto/src/payload.rs` states the rule in full.

use crate::payload::{absent_or_typed, non_empty, PayloadError, ServerPayload};
use serde::{Deserialize, Serialize};

/// The channel that carries the deploy and root frame kinds, alongside
/// `control` and `trace/<model_id>`.
pub const UPDATE: &str = "update";

/// Server to phone: a build is staged and waiting for approval.
pub const DEPLOY_CARD: &str = "deploy_card";
/// Server to phone: the outcome of an install the phone approved.
pub const DEPLOY_RESULT: &str = "deploy_result";
/// Server to phone: the updater's identity, for the phone to enrol a
/// deploy-signing key with.
pub const DEPLOY_FINGERPRINT: &str = "deploy_fingerprint";
/// Phone to server: the approval or refusal of a card.
pub const DEPLOY_RESPONSE: &str = "deploy_response";
/// Phone to server: registers a device's deploy-signing key.
pub const DEPLOY_ENROLL: &str = "deploy_enroll";
/// Phone to server: confirms that the new build works. Sent automatically by
/// any enrolled device running the candidate app once it connects to the
/// restarted daemons. `tunneld` forwards it to the updater as
/// [`TunToUpdater::Commit`] with the session's device id, and the updater's
/// watchdog processes it.
pub const DEPLOY_COMMIT: &str = "deploy_commit";

/// Server to phone: a resident asked to run one command as root.
pub const ROOT_CARD: &str = "root_card";
/// Server to phone: the outcome of a root request.
pub const ROOT_RESULT: &str = "root_result";

/// One thing a staged build will replace, and how large the replacement is.
///
/// Both fields are required: the operator is shown the target list as the
/// complete list of what an approval authorizes replacing, and a row without
/// its size leaves that list incomplete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployTarget {
    pub name: String,
    pub bytes: u64,
}

/// A build staged in quarantine, offered to the phone for approval.
///
/// `request_id`, `bundle_sha256` and `serial` are the only fields
/// [`deploy_inner_string`] binds a signature to. They are required for the
/// reason [`crate::payload::FileWindow::offset`] is: no sender older than
/// this type exists, so no sender omits them. `targets` is required for the
/// reason [`crate::payload::Activity::models`] is: the card is the operator's
/// complete list of what an approval authorizes replacing, and a card
/// silently missing a row shows less than what is signed for.
///
/// `claimed_commit` and `claimed_summary` are text supplied by the process
/// that staged the build, carried for display and never covered by the
/// signature. A device that presents either as verified presents an unsigned
/// claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployCard {
    /// Correlates an approval and a later commit with this card. Single use:
    /// the value must not be accepted for a second approval.
    pub request_id: String,
    /// The staged bundle's SHA-256, hex-encoded. This is the value a
    /// signature over [`deploy_inner_string`] attests to.
    pub bundle_sha256: String,
    /// A short form of the hash, for display only. The signature does not
    /// cover it.
    pub short_hash: String,
    /// The staging attempt, so a card superseded by a newer one cannot be
    /// committed.
    pub serial: u64,
    pub targets: Vec<DeployTarget>,
    /// When quarantine finished staging this build, ms since the epoch.
    pub staged_at: u64,
    /// When this card stops being answerable, ms since the epoch.
    pub expires_at: u64,
    /// The build's origin as the build pipeline reports it, for display. The
    /// signature does not cover it.
    pub provenance: String,
    /// The commit the staging process says this build was built from, if it
    /// gave one. Unverified, as the module documentation describes.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub claimed_commit: Option<String>,
    /// A one-line description from the staging process, if it gave one.
    /// Unverified, like `claimed_commit`.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub claimed_summary: Option<String>,
    /// True when the updater will run this install under its watchdog, so the
    /// build must be committed from a phone or it is rolled back. Absent
    /// parses as false, and false is omitted, so a card from an updater that
    /// predates the field serializes to the same bytes.
    #[serde(default, skip_serializing_if = "is_false")]
    pub watchdog: bool,
    /// True when the previous install ended in a failed rollback and no
    /// later install has been confirmed since.
    #[serde(default, skip_serializing_if = "is_false")]
    pub previous_rollback_failed: bool,
}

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

pub const SHA256_HEX_LEN: usize = 64;

/// Checked here rather than by later readers of
/// `bundle_sha256`, because the card is what the operator is shown as the
/// complete statement of what an approval authorizes, and a card whose hash
/// has the wrong length must never reach a device. Uppercase is refused
/// rather than folded: two spellings of one digest would have to be compared
/// case-insensitively everywhere the hash is matched against quarantine's
/// record, and refusing uppercase removes that requirement.
fn is_lowercase_sha256_hex(s: &str) -> bool {
    s.len() == SHA256_HEX_LEN
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

/// The outcome of an install the phone approved.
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
    /// The staged build this request named was removed without being
    /// installed (cancelled, or past its expiry). A phone treats it as ending
    /// that card and draws nothing for it.
    Withdrawn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployResult {
    /// The card this answers. Required and checked non-empty, for the reason
    /// [`crate::payload::ApprovalAck::request_id`] gives: a result without a
    /// request id cannot be matched to any card.
    pub request_id: String,
    pub serial: u64,
    pub outcome: DeployOutcome,
    /// Free text describing the outcome. Accepting any value is safe because,
    /// unlike `outcome`, no code branches on it.
    #[serde(default)]
    pub message: String,
    /// The build id of the install, if the updater reported one.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub candidate_build: Option<String>,
    /// Why the outcome happened, as one word of [`deploy_reason`]: a word of
    /// [`deploy_reason::REFUSED`] for `refused`, a word of
    /// [`deploy_reason::ROLLBACK`] for `rolled_back` and `rollback_failed`.
    /// The app draws its own sentence for the word and keeps `message` as
    /// the detail behind it. Open text on the wire, like `message`, so a
    /// word added later does not make the whole result unparseable; a reader
    /// treats an absent or unknown word as no word. `install_failed` is the
    /// catch-all every older updater sends for any failed install, and a
    /// reader keeps a sentence for it.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub outstanding_rollback_failure: bool,
}

/// The closed words [`DeployResult::reason`] carries. Each names one cause
/// the app has a fixed sentence for, so the updater's free-text `message`
/// never has to be the line the operator reads.
pub mod deploy_reason {
    /// `tunneld` has no updater configured to hand the approval to.
    pub const NO_UPDATER: &str = "no_updater";
    /// The stage's approval window had closed.
    pub const EXPIRED: &str = "expired";
    /// The request was already approved once; an approval is single-use.
    pub const ALREADY_USED: &str = "already_used";
    /// The request names no pending stage.
    pub const NOT_WAITING: &str = "not_waiting";
    /// No pinned deploy key verifies the approval, or none is pinned.
    pub const KEY_NOT_TRUSTED: &str = "key_not_trusted";
    /// The approval's payload could not be read.
    pub const INVALID: &str = "invalid";
    /// The approval's hash or serial differs from the staged bundle's.
    pub const MISMATCH: &str = "mismatch";
    /// The updater's own store failed while handling the approval.
    pub const INTERNAL: &str = "internal";
    /// A root command holds the updater's slot.
    pub const ROOT_RUNNING: &str = "root_running";
    /// An earlier install is still waiting for its confirmation.
    pub const PREVIOUS_PENDING: &str = "previous_pending";
    /// The running build could not be copied aside before the install.
    pub const NOT_COPIED: &str = "not_copied";
    /// The updater's install record could not be written.
    pub const RECORD_UNSAVED: &str = "record_unsaved";
    /// The approved bundle could not be unpacked; nothing was written.
    pub const NOT_UNPACKED: &str = "not_unpacked";

    /// No device confirmed the new build within the commit window.
    pub const NO_DEVICE_REACHED: &str = "no_device_reached";
    /// Any failed install, from an updater older than the finer words below.
    pub const INSTALL_FAILED: &str = "install_failed";
    /// Some files of the new build could not be written.
    pub const FILES_NOT_WRITTEN: &str = "files_not_written";
    /// A daemon restart failed or overran its limit.
    pub const RESTART_FAILED: &str = "restart_failed";
    /// The install stopped before it finished (the installer ended, or the
    /// updater itself stopped).
    pub const INSTALL_INTERRUPTED: &str = "install_interrupted";
    /// The updater's install record could not be read.
    pub const RECORD_UNREADABLE: &str = "record_unreadable";

    /// Every word a `refused` result carries.
    pub const REFUSED: &[&str] = &[
        NO_UPDATER,
        EXPIRED,
        ALREADY_USED,
        NOT_WAITING,
        KEY_NOT_TRUSTED,
        INVALID,
        MISMATCH,
        INTERNAL,
        ROOT_RUNNING,
        PREVIOUS_PENDING,
        NOT_COPIED,
        RECORD_UNSAVED,
        NOT_UNPACKED,
    ];

    /// Every word a `rolled_back` or `rollback_failed` result carries.
    pub const ROLLBACK: &[&str] = &[
        NO_DEVICE_REACHED,
        INSTALL_FAILED,
        FILES_NOT_WRITTEN,
        RESTART_FAILED,
        INSTALL_INTERRUPTED,
        RECORD_UNSAVED,
        RECORD_UNREADABLE,
    ];
}

impl ServerPayload for DeployResult {
    const KINDS: &'static [&'static str] = &[DEPLOY_RESULT];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("request_id", &self.request_id)
    }
}

/// The `deploy_fingerprint` frame body `tunneld` sends. `fingerprint_frame`
/// in `crates/tunneld/src/cardlink.rs` builds one of these and serializes it.
///
/// Narrower than the card.sock [`UpdaterToTun::Fingerprint`] variant it is
/// built from: it has no `device_id`, because it is sent as a `Direct` frame
/// to one device's own connection, and an address repeated in the body could
/// disagree with the recipient.
///
/// The operator compares this fingerprint by eye at the desk when enrolling
/// the deploy key, so its shape is a typed struct pinned by a conformance
/// vector rather than an untyped `serde_json::json!` at the construction
/// site.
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

/// Messages from the updater daemon to `tunneld` on card.sock. Like
/// [`crate::link::CpToTun`], unauthenticated and tolerant of unknown fields,
/// for the same reason.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum UpdaterToTun {
    Card(DeployCard),
    Result(DeployResult),
    /// The updater's identity, for a phone that has not yet enrolled a
    /// deploy-signing key with it.
    ///
    /// The nonce is the enrol request's nonce, echoed. The phone matches
    /// direct answers strictly by nonce and silently drops any it cannot
    /// match, so a fingerprint without the nonce could never be delivered.
    Fingerprint {
        device_id: String,
        fingerprint: String,
        nonce: String,
    },
    /// A resident's request to run one command as root, for the phone to
    /// approve or decline.
    RootCard(RootCard),
    RootResult(RootResult),
}

/// Messages from `tunneld` to the updater daemon on card.sock. The
/// counterpart of [`crate::link::TunToCp`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TunToUpdater {
    /// A `root_response` frame, forwarded whole so the updater verifies the
    /// inner signature itself, for the reason given on
    /// [`TunToUpdater::Response`]. The device id comes from the session,
    /// never the frame body.
    RootResponse {
        device_id: String,
        payload: serde_json::Value,
    },
    /// A `deploy_response` frame, forwarded whole.
    ///
    /// The payload is the entire verified outer payload `tunneld` received,
    /// not narrowed to any field, because the updater re-parses it and
    /// verifies the *inner* signature over [`deploy_inner_string`] itself.
    /// Narrowing it here would let `tunneld` decide what the inner
    /// verification can read.
    Response {
        /// Taken from the session that sent the frame, never from the frame
        /// body, as for [`crate::link::TunToCp::TailRequest`]: a body that
        /// could name the device would let one enrolled phone answer for
        /// another.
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
    /// A `deploy_commit` frame: a device confirms a build running under the
    /// watchdog. Any enrolled device running the candidate app sends it
    /// automatically, without operator action. `tunneld` forwards it here
    /// with the session's device id, never one from the frame body. The
    /// updater's watchdog accepts it only while that install awaits a commit.
    /// Unsigned.
    Commit {
        device_id: String,
        request_id: String,
    },
}

/// The shape of [`TunToUpdater::Response::payload`] after the outer
/// signature has been verified and the bytes passed to the updater daemon for
/// its own independent parse. It is the design's approval payload plus one
/// field for the inner signature, which must be sent somewhere and is not
/// part of what it signs:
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
/// **These fields are not the bytes the inner signature covers.**
/// [`deploy_inner_string`] builds those, and a verifier passes it values from
/// its own records, never from this struct's fields. That function's
/// documentation explains why passing it the three values parsed from a
/// `DeployResponseInner` would defeat the design. `action`, `request_id` and
/// `bundle_sha256` are here so the phone can show the operator what it is
/// about to sign, and so a verifier can compare the claim against its own
/// state. The signature does not cover the claim.
///
/// `deploy_sig` is base64, standard alphabet, **with padding** (the encoding
/// [`crate::identity::signed_body`] uses for its `sig` field), decoding to
/// exactly 64 bytes, an ed25519 signature.
///
/// This type states the *shape* only: field names and JSON types. It does not
/// enforce the hex-length, action-word or signature checks that
/// `verify_deploy` in `crates/tunel-updated/src/verify.rs` applies, and
/// `verify_deploy` neither constructs nor consumes it. The type records the
/// shape once, checked against a conformance vector
/// (`crates/proto/tests/vectors/proto-update/deploy_response_envelope.json`)
/// as every other shape in this crate is.
///
/// Unknown fields are **accepted and ignored**, unlike in
/// [`deploy_inner_string`]'s signed bytes: this envelope is not what a
/// signature covers, so a field added by a later version costs nothing to
/// ignore. [`crate::payload`] bodies and [`crate::link`]'s internal-link enums
/// follow the same rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployResponseInner {
    pub action: String,
    pub request_id: String,
    pub bundle_sha256: String,
    pub serial: u64,
    pub deploy_sig: String,
}

/// The `action` word inside [`deploy_inner_string`]'s canonical form.
///
/// **Deliberately not `DEPLOY_COMMIT` or the literal `"deploy_commit"`.** The
/// outer signed actions in [`crate::action`] sign `payload.to_string()` over
/// a JSON object tagged `#[serde(tag = "action")]`: the same construction,
/// with the same key name, canonicalization and signing curve. No outer
/// signed action uses this word (`SignedAction::Deploy` signs `deploy`). But
/// `deploy_commit` is a phone-to-server frame kind, and this project signs
/// phone-to-server frames that carry authority, so a later signed
/// `deploy_commit` action over `bundle_sha256`, `request_id` and `serial`
/// would produce signing input byte-identical to this function's if both
/// used the same word. Only key management would then separate the outer
/// signed-action scheme from the inner deploy-key scheme. A compiler does not
/// catch a collision between signature namespaces, it stays invisible until
/// exploited, and it cannot be fixed once a phone has enrolled a deploy key
/// against the old bytes. The literal carries a version so that a later
/// change in what it authorizes, such as a second inner action, gets a new
/// constant rather than reusing this one.
pub const DEPLOY_INNER_ACTION: &str = "tunel.deploy.inner/1";

/// The canonical bytes a deploy's inner signature covers: `request_id`,
/// `bundle_sha256` and `serial`, and nothing else.
///
/// Built by serializing a [`serde_json::Value`] rather than formatting a
/// string by hand, so `serde_json` escapes each field. `serde_json::Map` in
/// this workspace is a `BTreeMap` (no crate here enables the `preserve_order`
/// feature), so the keys are serialized in alphabetical order: `action`,
/// `bundle_sha256`, `request_id`, `serial`. The order comes from the map
/// type, not from the order of the keys in this source. A JavaScript object
/// preserves insertion order, so **the phone must insert the keys in exactly
/// this order** (`action`, `bundle_sha256`, `request_id`, `serial`) for
/// `JSON.stringify` to produce the same bytes. A phone that inserted them in
/// another order would sign bytes this function never produces, and the
/// updater's reconstruction would never match them.
///
/// The `action` value is the fixed [`DEPLOY_INNER_ACTION`] literal, which
/// places the inner signature in a namespace separate from the outer signed
/// actions. That constant's documentation explains why the separation is
/// required.
///
/// **The invariant the feature depends on: the verifier must build this
/// string from its own staging record, never from the three values the
/// device sent.** The updater recorded the `request_id`, `bundle_sha256` and
/// `serial` it staged before it showed the phone a card, and a signature
/// check may read only that copy. A verifier that took the three values from
/// the forwarded [`TunToUpdater::Response`] payload would accept a signature
/// over whatever the device claimed. Every test in this crate would still
/// pass, and the signature would no longer be bound to the build in
/// quarantine. The device's copy exists only so the phone can show the
/// operator what it is about to sign.
///
/// The inner signature is only as strong as the key it is checked against,
/// so **`deploy_enroll` must itself be signed by the device's identity key**,
/// the key [`crate::action`]'s `SignedAction`s use, verified the same way at
/// the same boundary. A `deploy_pub` registered from an unsigned or wrongly
/// verified `deploy_enroll` is not tied to any enrolled device. A signature
/// under it would show only that someone holding some key agreed, which adds
/// nothing to the first key layer.
pub fn deploy_inner_string(request_id: &str, bundle_sha256: &str, serial: u64) -> String {
    serde_json::json!({
        "action": DEPLOY_INNER_ACTION,
        "bundle_sha256": bundle_sha256,
        "request_id": request_id,
        "serial": serial,
    })
    .to_string()
}

/// The `action` word inside [`root_inner_string`]'s canonical form. Distinct
/// from [`DEPLOY_INNER_ACTION`], so a signature made for a deploy can never
/// be accepted for a root command, nor the reverse.
pub const ROOT_INNER_ACTION: &str = "tunel.root.inner/1";

/// The maximum size of a serialized [`RootCard`]. The phone shows the whole
/// command, so a command too long to show in full is refused rather than
/// shortened.
pub const ROOT_CARD_MAX_BYTES: usize = 16 * 1024;
// Leaves room in a frame for the envelope.
const _: () = assert!(ROOT_CARD_MAX_BYTES < crate::frame::MAX_FRAME_BYTES);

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
    /// The session that asked, if the updater could determine it. The phone
    /// names the session from this, and shows a generic title without it.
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
    pub fn fits(&self) -> bool {
        serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() <= ROOT_CARD_MAX_BYTES)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootOutcome {
    /// Not a final outcome: the approval was accepted and the command has
    /// started. Published as soon as the updater commits to the run, and
    /// replayed to each new card connection while the command runs, so a
    /// phone that reloads shows "running" rather than a card it could approve
    /// again. Another outcome always follows for the same request.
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
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub exit_code: Option<i32>,
    /// Free text, as [`DeployResult::message`] is.
    #[serde(default)]
    pub message: String,
}
