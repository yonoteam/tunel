//! Both daemons parse signed actions with this type.
//!
//! A device signs the JSON string in `body.payload`. All command parameters,
//! including the target resident or directory, must come from those signed
//! bytes. The parser receives no unsigned routing fields, so a handler cannot
//! substitute another target. A nonce alone cannot prevent target substitution,
//! even when the nonce log prevents replay.
//!
//! Required fields have no defaults. Defaulting a missing target to an empty
//! string would execute a command against an id the device did not sign.
//!
//! The daemon `tunneld` verifies and parses at the boundary. The control plane
//! parses again because its link has no authentication of its own. Both use
//! [`ActionError::reason`] so the same invalid payload produces the same closed
//! refusal reason at either boundary.
//!
//! ## Signed payloads reject unknown fields
//!
//! Ignoring a signed field could execute a different command from the one the
//! operator authorized. Signed action schemas therefore reject unknown fields.
//! Reserve closed protocol schemas for fields that grant or withhold authority.
//! Envelopes and read paths accept additive fields to avoid a protocol version
//! change that would require the phone app to be force-closed.

use crate::link::RefusalReason;
use serde::{Deserialize, Deserializer, Serialize};

/// Maximum normalized resident name length, measured in Unicode scalar values.
pub const MAX_RESIDENT_NAME_CHARS: usize = 80;

/// The ids in one bulk-forget request must fit in a single signed frame.
///
/// An oversized frame exceeds [`crate::frame::MAX_FRAME_BYTES`] and is dropped
/// without a refusal reason. With every id at `tunneld::registry::MAX_MODEL_ID_LEN`,
/// this cap leaves a few KiB below the frame limit for the envelope and
/// signature. The session tests in `tunneld` sign that worst-case request and
/// check its size against the frame limit. Removal itself needs no count limit.
pub const MAX_FORGET_MANY: usize = 400;

#[derive(Debug, thiserror::Error)]
pub enum ActionError {
    /// No payload string is available to parse or verify. The caller remains
    /// responsible for signature verification.
    #[error("the signed body carries no payload string")]
    NoPayload,
    /// The bytes name an unknown action or contain a missing, wrongly typed,
    /// or surplus field. The source error identifies the field.
    #[error("{source}")]
    Malformed {
        /// The parser error may be logged on the server but must not be sent to
        /// the device. An unknown field's name contains sender-supplied bytes.
        #[source]
        source: serde_json::Error,
        /// Classified before the parse returns, while the signed bytes are
        /// available. The returned error does not retain those bytes. Both
        /// daemons report this reason through [`ActionError::reason`].
        reason: RefusalReason,
    },
}

impl ActionError {
    /// Both daemons must report the same refusal reason for the same payload.
    ///
    /// The daemon `tunneld` enforces the boundary, and the control plane checks
    /// again on its unauthenticated link. Storing the classification on the error
    /// keeps their refusal records consistent.
    ///
    /// Only the closed reason is written to the trace and sent to the phone.
    /// An unknown field's name contains sender-supplied bytes and must not enter
    /// the operator's trace.
    pub fn reason(&self) -> RefusalReason {
        match self {
            Self::NoPayload => RefusalReason::Malformed,
            Self::Malformed { reason, .. } => *reason,
        }
    }
}

/// Classify the payload structure before interpreting the parser error.
///
/// Check that the bytes form an object and that `action` names a supported
/// action. Then use the parser message to classify field errors.
///
/// The parser reports both an unknown action and an unknown stop mode as
/// "unknown variant". Checking the action first prevents an unsupported mode
/// from being reported as [`RefusalReason::UnknownAction`].
fn classify(payload: &str, err: &serde_json::Error) -> RefusalReason {
    let Ok(serde_json::Value::Object(fields)) = serde_json::from_str::<serde_json::Value>(payload)
    else {
        // Field-level reasons apply only to JSON objects.
        return RefusalReason::Malformed;
    };
    match fields.get("action") {
        None => return RefusalReason::MissingField,
        Some(serde_json::Value::String(word)) if !names_an_action(word) => {
            return RefusalReason::UnknownAction
        }
        Some(serde_json::Value::String(_)) => {}
        Some(_) => return RefusalReason::WrongType,
    }
    let message = err.to_string();
    if message.starts_with("missing field") {
        RefusalReason::MissingField
    } else if message.starts_with("unknown field") {
        RefusalReason::UnknownField
    } else if message.starts_with("invalid type")
        || message.starts_with("invalid value")
        || message.starts_with("unknown variant")
    {
        // The action is supported, so "unknown variant" refers to an inner
        // enum such as the stop mode. Reject an unsupported mode rather than
        // defaulting it to the stronger stop.
        RefusalReason::WrongType
    } else {
        // Duplicate fields and other invalid object content are malformed.
        RefusalReason::Malformed
    }
}

/// Probe [`SignedAction`] instead of maintaining another action list.
///
/// The probe contains only `action`. A supported action may fail on its missing
/// fields. An "unknown variant" error can only refer to the action tag because
/// the probe contains no inner enum fields. That inference is unsafe on the
/// full payload.
///
/// Deserialize directly to avoid recursing through
/// [`SignedAction::from_payload_str`], which calls this classifier on failure.
fn names_an_action(word: &str) -> bool {
    let probe = serde_json::json!({ "action": word }).to_string();
    match serde_json::from_str::<SignedAction>(&probe) {
        Ok(_) => true,
        Err(err) => !err.to_string().starts_with("unknown variant"),
    }
}

/// The phone requests `stop`, and the CLI also supports `interrupt`.
/// Reject any other mode rather than defaulting to [`StopMode::Stop`], which
/// would leave the harness down when the client requested an unsupported mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopMode {
    /// Kill the harness and relaunch the session.
    Interrupt,
    /// Kill the harness and leave it down.
    #[default]
    Stop,
}

/// Omitting `mode` selects the stronger stop, [`StopMode::Stop`], which kills
/// the harness and leaves it down. This preserves the behavior for clients
/// that omit the field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stop {
    pub model_id: String,
    #[serde(default)]
    pub mode: StopMode,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

/// Ask the harness to summarize the conversation and continue from the summary.
///
/// Compaction is signed because it irreversibly changes working context. A
/// stopped session can resume with its context intact. Session authentication
/// alone suffices for `chat`, `browse`, and `read`, but not for compaction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compact {
    pub model_id: String,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

/// The harness model determines the cost of subsequent turns. The choice is
/// durable and reapplied on relaunch. Durable resident configuration set from
/// a phone requires a signature, as with the harness selection in [`Launch`].
/// Unlike [`Compact`], this change is reversible: another selection can restore
/// the prior model. Sending `chat` spends at the already configured rate.
///
/// The field `model_id` identifies the resident. The field `harness_model`
/// identifies the AI model. These namespaces have been confused before, so do
/// not name new AI-model fields `model`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetHarnessModel {
    pub model_id: String,
    /// The field holds the harness's exact value. A harness may offer aliases but
    /// report full ids, so translating between them could sign an inferred choice.
    pub harness_model: String,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalResponse {
    pub model_id: String,
    pub request_id: String,
    /// Omission targets harness permission requests for compatibility with
    /// phones that cannot answer other approval classes.
    #[serde(default)]
    pub target_kind: ApprovalTargetKind,
    /// The string is open: an unsupported decision is acknowledged as
    /// `invalid` and leaves the card pending for another answer. Rejecting it at
    /// parse would leave the phone without an acknowledgement.
    pub decision: String,
    /// Read only when the decision is `answer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    /// A note applies to the whole card when it asks multiple questions.
    /// Keep it separate from `reply`: adapters split that string at `", "` to
    /// match labels to questions. Inserting prose there could split at commas
    /// and treat fragments as choices the operator never made.
    ///
    /// Single-question cards already have a text field. Omit this field for
    /// those cards and when the operator wrote no note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The field holds the harness's "don't ask again" offer as JSON. The control
    /// plane forwards it only when it equals an offer in the original request,
    /// so an interpreted or reconstructed value would break that comparison.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<serde_json::Value>,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

/// The signed subtype prevents a harness permission answer from being
/// reinterpreted as a write grant, the only non-harness request class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalTargetKind {
    #[default]
    HarnessPermission,
    WriteGrant,
}

/// Cooperative native cancellation requires a current generation and a
/// persisted, measured per-agent capability before the handler can route it to
/// the adapter. The signed fields are parsed as a closed schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelNative {
    pub model_id: String,
    pub native_generation: u64,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub path: String,
    /// Omission does not authorize directory creation.
    #[serde(default)]
    pub create: bool,
    /// Default to Claude Code so phones that predate this field still start
    /// the harness their payloads originally selected.
    #[serde(default, skip_serializing_if = "crate::harness::Harness::is_default")]
    pub harness: crate::harness::Harness,
    /// Optional so phones that omit the requested display name remain valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The field is a string rather than [`crate::harness::Provider`] so an
    /// unsupported provider reaches the launch handler and receives a reasoned
    /// refusal, instead of failing to parse at the boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The field holds the provider's exact model name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_model: Option<String>,
    /// True when this resident may send coordinator messages to other residents.
    #[serde(default, skip_serializing_if = "is_false")]
    pub coordinator: bool,
    /// True when this resident may launch child residents.
    #[serde(default, skip_serializing_if = "is_false")]
    pub can_spawn: bool,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

fn is_false(flag: &bool) -> bool {
    !*flag
}

/// Resume with the session's existing transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resume {
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

/// Remove a session and its trace, irreversibly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forget {
    pub model_id: String,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

fn deserialize_bounded_model_ids<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let model_ids = Vec::<String>::deserialize(deserializer)?;
    if model_ids.is_empty() {
        return Err(serde::de::Error::custom("model_ids must not be empty"));
    }
    if model_ids.len() > MAX_FORGET_MANY {
        return Err(serde::de::Error::custom(
            "model_ids exceeds MAX_FORGET_MANY",
        ));
    }
    Ok(model_ids)
}

/// Every signed action except [`Preview`] requires a nonempty nonce.
///
/// Reject empty values at parse so the refusal is [`RefusalReason::Malformed`]
/// and carries no nonce. Parsing precedes nonce spending, so this failure
/// consumes nothing. Admission also enforces [`crate::command::NonceRule::Required`]
/// to prevent replay if an action struct omits this deserializer.
fn deserialize_nonempty_nonce<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let nonce = String::deserialize(deserializer)?;
    if nonce.is_empty() {
        return Err(serde::de::Error::custom("nonce must not be empty"));
    }
    Ok(nonce)
}

/// Remove several residents and their traces, irreversibly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgetMany {
    #[serde(deserialize_with = "deserialize_bounded_model_ids")]
    pub model_ids: Vec<String>,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

/// Approve a staged deploy with two independent signatures.
///
/// The device identity signature covers all fields in this payload.
/// The field `deploy_sig` contains an inner signature by the deploy key
/// registered through [`DeployEnroll`]. The updater verifies it over
/// [`crate::update::deploy_inner_string`]`(request_id, bundle_sha256, serial)`,
/// reconstructed from its own staging record. Never reconstruct that string
/// from the device-supplied fields. This boundary verifies only the outer
/// signature and forwards the inner signature without verifying it.
///
/// The signed action word is `deploy`, but its frame kind is
/// [`crate::update::DEPLOY_RESPONSE`] (`deploy_response`). This is the only signed
/// kind whose action word differs from its frame kind. Preserve that mapping
/// when comparing [`SignedAction::name`] with the frame kind. It matches
/// `DEPLOY_ACTION` in `crates/tunel-updated/src/verify.rs` and the contract of
/// [`crate::update::DeployResponseInner`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deploy {
    pub request_id: String,
    pub bundle_sha256: String,
    pub serial: u64,
    pub deploy_sig: String,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

/// Bind the deploy-signing key to the enrolled device identity. Enrollment
/// requires that device's identity signature, as for every [`SignedAction`].
/// Without that verification, the inner signature on a later [`Deploy`] would
/// not establish a binding to an enrolled device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeployEnroll {
    pub deploy_pub: String,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

/// Revoke access for the target enrolled device.
///
/// The requesting device signs these bytes, while `device_id` identifies the
/// target device. Requiring those ids to match at the boundary would reject
/// valid revocations. The revoke operation separately refuses self-revocation.
///
/// Read the target from the signed payload. Reading it from the unsigned frame
/// would allow approval for one device to revoke another, including the phone
/// the operator is using. This is why session authentication alone is insufficient.
///
/// The field `device_id` identifies an enrolled device. In resident actions,
/// `model_id` identifies a resident, not its AI model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeDevice {
    /// The device to remove — never the sender.
    pub device_id: String,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

/// Checking usage starts one process per harness under the operator's
/// credentials, in a dedicated empty directory, and kills it at a deadline.
/// It changes no operator data, but unlike `browse` and `read` it creates
/// processes and therefore requires a signature.
///
/// There is no target. Freshness and a required nonempty nonce prevent a
/// captured payload from repeatedly starting harnesses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageLimits {
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

/// Fetching the Codex model offer starts a harness process under the
/// operator's credentials, as [`UsageLimits`] does. A signature, freshness, and
/// a required nonempty nonce prevent repeated process starts from a captured
/// payload. The answer is correlated by nonce.
///
/// Identify the row with the same harness and provider values as [`Launch`].
/// Omitting both selects the default Claude Code row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchModels {
    #[serde(default, skip_serializing_if = "crate::harness::Harness::is_default")]
    pub harness: crate::harness::Harness,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch. Read by
    /// [`crate::freshness::check_issued_at`], as for every other signed action.
    #[serde(default)]
    pub issued_at: u64,
}

/// Mint a preview URL for a file inside the resident's working directory.
/// The URL is a bearer credential: its holder can read the file without the
/// authenticated Noise session required for `read`. Minting it therefore
/// requires a signature.
///
/// The nonce remains optional for clients that omit it: preview mints a file
/// URL for a device that can already `read` that file. When present, the nonce
/// stays inside the signed payload and correlates the preview answer. An
/// absent or empty nonce provides no single-use protection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    pub model_id: String,
    pub path: String,
    /// Accepted and ignored for compatibility with installed apps that sign
    /// this field. Preview serves only PDFs, so it has no script-execution mode.
    /// Removing the field would make those payloads fail `deny_unknown_fields`.
    #[serde(default)]
    pub scripts: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

/// Opening an app starts its process and relays a port to it. The process has
/// write authority over a folder, so opening requires a signature.
///
/// The field `screen` is a phone app-screen id: 128 random bits in hex,
/// generated once per screen and reused on automatic reopens. A late
/// `close_app` from an older screen must not stop a newer one.
///
/// Although typed as an `Option` like [`Preview::nonce`], the nonce must be
/// present and nonempty. The answer echoes it, and accepting its absence would
/// prevent correlation and allow replay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenApp {
    pub model_id: String,
    pub path: String,
    pub screen: String,
    #[serde(deserialize_with = "deserialize_required_nonce")]
    pub nonce: Option<String>,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// A signature authenticates bytes, not their age.
    /// The check in [`crate::freshness::check_issued_at`] rejects stale commands,
    /// including the zero produced when this field is absent.
    #[serde(default)]
    pub issued_at: u64,
}

/// One part of a whole-file save into a resident's working directory.
///
/// Signed because it changes a file the operator owns. Every field comes
/// from inside the signature, the target above all: a path or resident read
/// from the unsigned frame would let a signature over one save write another
/// file.
///
/// A save is one upload, cut into `parts` signed commands that share
/// `upload_id`. Each part is its own command with its own nonce, because
/// `tunneld` routes an answer by nonce and drops that route after the first
/// answer, and every part is answered. The control plane writes the file once,
/// after the last part, and only if the file on disk still hashes to
/// `base_sha256`, the hash of the bytes the device loaded. A file changed
/// since is never overwritten.
///
/// The shape is checked at parse, so both enforcers refuse the same payload
/// the same way: `upload_id` is 1 to 64 lower-case hex characters,
/// `base_sha256` is 64, `parts` is at least one and `part` is below it.
/// An empty file is one part with empty `text`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "WriteFileFields")]
pub struct WriteFile {
    pub model_id: String,
    /// Relative to the resident's working directory, as a `read` names it.
    pub path: String,
    pub upload_id: String,
    /// Zero-based.
    pub part: u32,
    pub parts: u32,
    pub base_sha256: String,
    pub text: String,
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch. Read by
    /// [`crate::freshness::check_issued_at`], as for every other signed action.
    pub issued_at: u64,
}

/// The fields as they arrive, before [`WriteFile`]'s checks across them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteFileFields {
    model_id: String,
    path: String,
    upload_id: String,
    part: u32,
    parts: u32,
    base_sha256: String,
    text: String,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    nonce: String,
    #[serde(default)]
    issued_at: u64,
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl TryFrom<WriteFileFields> for WriteFile {
    type Error = String;

    fn try_from(f: WriteFileFields) -> Result<Self, String> {
        if f.upload_id.is_empty() || f.upload_id.len() > 64 || !is_lower_hex(&f.upload_id) {
            return Err("upload_id must be 1 to 64 lower-case hex characters".into());
        }
        if f.base_sha256.len() != 64 || !is_lower_hex(&f.base_sha256) {
            return Err("base_sha256 must be 64 lower-case hex characters".into());
        }
        if f.parts == 0 || f.part >= f.parts {
            return Err("part must be below parts, and parts at least one".into());
        }
        Ok(WriteFile {
            model_id: f.model_id,
            path: f.path,
            upload_id: f.upload_id,
            part: f.part,
            parts: f.parts,
            base_sha256: f.base_sha256,
            text: f.text,
            nonce: f.nonce,
            issued_at: f.issued_at,
        })
    }
}

fn deserialize_required_nonce<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_nonempty_nonce(deserializer).map(Some)
}

/// Each action's closed fields come from the bytes covered by its signature.
/// Handlers must still compare the signed action word against the frame kind
/// to prevent execution as a different action. The check in
/// [`crate::command::CommandKind::accepts`] accounts for the `deploy` action's
/// `deploy_response` frame kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SignedAction {
    DictateBegin(DictateBegin),
    Stop(Stop),
    ApprovalResponse(ApprovalResponse),
    Launch(Launch),
    Resume(Resume),
    Forget(Forget),
    ForgetMany(ForgetMany),
    Deploy(Deploy),
    DeployEnroll(DeployEnroll),
    Preview(Preview),
    Compact(Compact),
    SetHarnessModel(SetHarnessModel),
    RevokeDevice(RevokeDevice),
    CancelNative(CancelNative),
    UsageLimits(UsageLimits),
    LaunchModels(LaunchModels),
    OpenApp(OpenApp),
    RootResponse(RootResponse),
    WriteFile(WriteFile),
}

/// Dictation admission reserves memory and inference work, so it requires a
/// signature. Subsequent audio uses a separate single-session capability.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DictateBegin {
    #[serde(deserialize_with = "crate::dictation::nonempty")]
    pub model_id: String,
    #[serde(deserialize_with = "crate::dictation::nonempty")]
    pub request_id: String,
    #[serde(deserialize_with = "crate::dictation::context")]
    pub left_context: String,
    #[serde(deserialize_with = "crate::dictation::context")]
    pub right_context: String,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    pub issued_at: u64,
}

/// An approval carries `root_sig`, the inner signature under the deploy key.
/// A decline omits it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootResponse {
    pub request_id: String,
    pub decision: RootDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_sig: Option<String>,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    pub issued_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootDecision {
    Approve,
    Decline,
}

impl SignedAction {
    /// Parse the signed string directly. Parsing through `serde_json::Value`
    /// would collapse duplicate fields to the last value and accept conflicting
    /// targets under one signature.
    pub fn from_payload_str(payload: &str) -> Result<Self, ActionError> {
        serde_json::from_str(payload).map_err(|source| ActionError::Malformed {
            reason: classify(payload, &source),
            source,
        })
    }

    /// The caller must verify the signature over this exact payload string.
    /// Parsing the signed envelope does not verify it. See
    /// [`crate::identity::verify_body`].
    pub fn from_signed_body(body: &serde_json::Value) -> Result<Self, ActionError> {
        let payload = body
            .get("payload")
            .and_then(|p| p.as_str())
            .ok_or(ActionError::NoPayload)?;
        Self::from_payload_str(payload)
    }

    /// The caller uses the signed action word for the frame-kind check, accounting
    /// for the `deploy` to `deploy_response` mapping in
    /// [`crate::command::CommandKind::accepts`].
    pub fn name(&self) -> &'static str {
        match self {
            Self::DictateBegin(_) => "dictate_begin",
            Self::Stop(_) => "stop",
            Self::ApprovalResponse(_) => "approval_response",
            Self::Launch(_) => "launch",
            Self::Resume(_) => "resume",
            Self::Forget(_) => "forget",
            Self::ForgetMany(_) => "forget_many",
            Self::Deploy(_) => "deploy",
            Self::DeployEnroll(_) => "deploy_enroll",
            Self::Preview(_) => "preview",
            Self::Compact(_) => "compact",
            Self::SetHarnessModel(_) => "set_harness_model",
            Self::RevokeDevice(_) => "revoke_device",
            Self::CancelNative(_) => "cancel_native",
            Self::UsageLimits(_) => "usage_limits",
            Self::LaunchModels(_) => "launch_models",
            Self::OpenApp(_) => "open_app",
            Self::RootResponse(_) => "root_response",
            Self::WriteFile(_) => "write_file",
        }
    }

    /// The device's signing timestamp in milliseconds since the epoch, checked
    /// by [`crate::freshness::check_issued_at`].
    ///
    /// Match the per-action field rather than moving it to the enum. Each closed
    /// struct must retain the field inside its `deny_unknown_fields` schema.
    pub fn issued_at(&self) -> u64 {
        match self {
            Self::DictateBegin(a) => a.issued_at,
            Self::Stop(a) => a.issued_at,
            Self::ApprovalResponse(a) => a.issued_at,
            Self::Launch(a) => a.issued_at,
            Self::Resume(a) => a.issued_at,
            Self::Forget(a) => a.issued_at,
            Self::ForgetMany(a) => a.issued_at,
            Self::Deploy(a) => a.issued_at,
            Self::DeployEnroll(a) => a.issued_at,
            Self::Preview(a) => a.issued_at,
            Self::Compact(a) => a.issued_at,
            Self::SetHarnessModel(a) => a.issued_at,
            Self::RevokeDevice(a) => a.issued_at,
            Self::CancelNative(a) => a.issued_at,
            Self::UsageLimits(a) => a.issued_at,
            Self::LaunchModels(a) => a.issued_at,
            Self::OpenApp(a) => a.issued_at,
            Self::RootResponse(a) => a.issued_at,
            Self::WriteFile(a) => a.issued_at,
        }
    }

    /// Correlate answers and enforce single use through the nonce log.
    /// Every action except [`Preview`] requires a nonce. A preview without one
    /// returns an empty string and cannot be checked for single use.
    pub fn nonce(&self) -> &str {
        match self {
            Self::DictateBegin(a) => &a.nonce,
            Self::Stop(a) => &a.nonce,
            Self::ApprovalResponse(a) => &a.nonce,
            Self::Launch(a) => &a.nonce,
            Self::Resume(a) => &a.nonce,
            Self::Forget(a) => &a.nonce,
            Self::ForgetMany(a) => &a.nonce,
            Self::Deploy(a) => &a.nonce,
            Self::DeployEnroll(a) => &a.nonce,
            Self::Preview(a) => a.nonce.as_deref().unwrap_or(""),
            Self::Compact(a) => &a.nonce,
            Self::SetHarnessModel(a) => &a.nonce,
            Self::RevokeDevice(a) => &a.nonce,
            Self::CancelNative(a) => &a.nonce,
            Self::UsageLimits(a) => &a.nonce,
            Self::LaunchModels(a) => &a.nonce,
            Self::OpenApp(a) => a.nonce.as_deref().unwrap_or(""),
            Self::RootResponse(a) => &a.nonce,
            Self::WriteFile(a) => &a.nonce,
        }
    }
}
