//! The signed actions, as one type both processes parse.
//!
//! A device signs a JSON string and sends it as `body.payload`; the signature
//! covers those bytes and nothing else. Everything that decides what the
//! command does therefore has to be read from inside them — the target above
//! all, because the target is what says which resident dies, which trace is
//! destroyed, or which directory a new process may write to.
//!
//! Two properties are structural here rather than remembered:
//!
//! * **There is no outer field to fall back to.** The parser is handed the
//!   signed bytes and nothing else, so a handler cannot complete a payload
//!   from the unsigned routing fields of the frame that carried it. A signed
//!   command whose target sat outside the signature would otherwise be a
//!   bearer token for stopping anything — the nonce correlates
//!   acknowledgements and is not replay defence.
//! * **An absent required field is a refusal, never an empty string.** A
//!   defaulted target does not fail; it runs against a session id nobody
//!   signed for.
//!
//! Both processes parse with this type. `tunneld` verifies the signature and
//! refuses at the boundary; the control plane parses again, because the link
//! between them is unauthenticated and neither may be the only enforcer. They
//! also both have to say *why* they refused, in the closed words a refusal
//! record carries, so that answer is [`ActionError::reason`] and lives on the
//! error rather than in each of them.
//!
//! ## Unknown fields are refused, and only here
//!
//! A field the signer wrote and the server ignored **changes the meaning of
//! what was signed** — the operator authorised one thing and the server did
//! another. That is the same error as reading a field the signer never
//! signed, from the other side. So a signed payload is closed.
//!
//! Nothing else in this protocol is. The envelope and every read path stay
//! lenient, because leniency is what allows an additive change without a
//! version bump, and a version bump is a phone that shows nothing until it is
//! force-closed. Strictness belongs where a field grants or withholds
//! authority; applied anywhere else it buys nothing and costs that.

use crate::link::RefusalReason;
use serde::{Deserialize, Deserializer, Serialize};

/// Maximum normalized resident name length, measured in Unicode scalar values.
pub const MAX_RESIDENT_NAME_CHARS: usize = 80;

/// Maximum number of resident ids accepted in one bulk-forget request.
///
/// Nothing in a removal needs a ceiling; the one thing that does is the
/// transport. The request is a single signed frame, so its ids have to fit
/// inside [`crate::frame::MAX_FRAME_BYTES`] — and a frame over that is not
/// refused with a reason, it is never delivered, and the phone reads silence.
/// This is the largest count that fits when every id is as long as the tunnel
/// allows (`tunneld::registry::MAX_MODEL_ID_LEN`), with a few KiB of headroom
/// for the envelope and the signature. `tunneld`'s session tests build that
/// worst case, signed, and measure it against the frame ceiling, so raising
/// this past what fits fails there rather than on a phone.
pub const MAX_FORGET_MANY: usize = 400;

/// Why a signed payload could not be read as a command.
#[derive(Debug, thiserror::Error)]
pub enum ActionError {
    /// The signed envelope had no `payload` string, so there are no signed
    /// bytes to read. Verifying the signature is the caller's job; this is
    /// only the observation that there is nothing to verify.
    #[error("the signed body carries no payload string")]
    NoPayload,
    /// The signed bytes are not one of the actions [`SignedAction`] lists,
    /// or one of its fields is missing, wrongly typed, or surplus. The wrapped
    /// message names the field. The enum is the list; a count written here
    /// would be a second source of truth that nothing updates.
    #[error("{source}")]
    Malformed {
        /// `serde`'s own account, which names the offending field. Useful in a
        /// log on the machine that holds the bytes already; never sent
        /// anywhere, because on a surplus field the name *is* the sender's
        /// bytes verbatim.
        #[source]
        source: serde_json::Error,
        /// Which class of malformation this was. Decided here, at the parse,
        /// because deciding it needs the signed bytes and this is the last
        /// place that holds them — see [`ActionError::reason`].
        reason: RefusalReason,
    },
}

impl ActionError {
    /// The class of malformation to report, as the closed word a refusal
    /// carries into the operator's trace.
    ///
    /// **Both enforcers answer this question and must answer it identically.**
    /// `tunneld` refuses at the trust boundary and the control plane refuses
    /// again on the unauthenticated loopback link; one payload gets one
    /// account of itself, whichever process saw it first, or the operator
    /// reads two different stories about the same frame. Living on the error
    /// itself is what makes disagreeing impossible rather than merely
    /// discouraged — it was written out twice by hand before this, and the two
    /// copies were kept in step by hand too.
    ///
    /// Only the class travels onward, never the field name: on a surplus field
    /// the name is the sender's own bytes, and a refusal exists to keep those
    /// out of a trace the operator reads.
    pub fn reason(&self) -> RefusalReason {
        match self {
            // No payload string at all, so there are no signed bytes that
            // could have been a command, whatever else the body carried.
            Self::NoPayload => RefusalReason::Malformed,
            Self::Malformed { reason, .. } => *reason,
        }
    }
}

/// Which class of malformation `serde` has just reported about `payload`.
///
/// The structural questions are asked of the bytes rather than read out of the
/// parser's message: whether they are an object at all, and whether the word in
/// `action` names an action this server has. Only a field-level fault is left
/// by then, and `serde` states which kind that is in the first two words of
/// what it says.
///
/// **The action word has to be settled before the message is read**, because
/// `serde` reports an unreadable action and an unreadable `mode` in identical
/// words — both are "unknown variant". Classifying on the message alone files
/// a stop asking for a mode this server does not have as a command this server
/// does not have.
fn classify(payload: &str, err: &serde_json::Error) -> RefusalReason {
    let Ok(serde_json::Value::Object(fields)) = serde_json::from_str::<serde_json::Value>(payload)
    else {
        // Not JSON, or JSON that is not the shape a command is at all, so no
        // field of it is worth naming.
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
        // A field of the wrong type, or a word this server does not have for a
        // field whose values are a closed set. The action word is settled
        // above, so an unknown variant here can only be an inner one — a stop
        // mode, say, which is refused rather than rounded up to the stronger
        // stop.
        RefusalReason::WrongType
    } else {
        // A field written twice, and anything else `serde` reports about bytes
        // that are an object but not a command.
        RefusalReason::Malformed
    }
}

/// Whether a word names one of the actions — asked of [`SignedAction`]
/// itself, so that there is no second list of the words to drift out of step
/// with the variants.
///
/// The probe carries the tag and nothing else. A word this server has fails on
/// the fields that action requires and the probe deliberately omits; a word it
/// does not have fails on the tag. Those are distinguishable from the message
/// because the probe holds no other field `serde` could read as an enum, so
/// "unknown variant" in the answer to this question can only ever be about the
/// tag — which is exactly what makes the same test unsafe on the real payload.
///
/// Deserialized directly rather than through [`SignedAction::from_payload_str`]:
/// that classifies its own failures, and classifying is what asked this.
fn names_an_action(word: &str) -> bool {
    let probe = serde_json::json!({ "action": word }).to_string();
    match serde_json::from_str::<SignedAction>(&probe) {
        Ok(_) => true,
        Err(err) => !err.to_string().starts_with("unknown variant"),
    }
}

/// How hard a stop is.
///
/// Both words are on the wire; the app only ever asks for `stop`, and
/// `interrupt` stays for the CLI. A word that is neither is refused rather
/// than rounded up to the stronger stop: a client asking for a mode this
/// server does not have has said something this server cannot honour, and
/// killing the resident outright is not the safe reading of that.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopMode {
    /// Kill the harness and relaunch the session.
    Interrupt,
    /// Kill the harness and leave it down.
    #[default]
    Stop,
}

/// Stop a resident. An absent `mode` is the stronger stop, which is what
/// every client that omits the field has always been given.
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
    /// Freshness is the half of replay defence a nonce was never doing: the
    /// signature says who wrote the command and that nothing changed it, and
    /// says nothing at all about when. Read by
    /// [`crate::freshness::check_issued_at`], which is also where the tolerance
    /// for the zero an older app leaves here is written down and argued.
    #[serde(default)]
    pub issued_at: u64,
}

/// Ask a resident's harness to summarise the conversation so far and carry on
/// from that summary.
///
/// Signed for the same reason a stop is. What the signed set carries is
/// authority a Noise session alone does not establish, and an irreversible
/// mutation of a session's working memory is that: `chat`, `browse` and `read`
/// are reads, and this is not one. A stopped session, by contrast, resumes with
/// its context intact, which makes this the less recoverable of the two.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compact {
    pub model_id: String,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// Freshness is the half of replay defence a nonce was never doing: the
    /// signature says who wrote the command and that nothing changed it, and
    /// says nothing at all about when. Read by
    /// [`crate::freshness::check_issued_at`], which is also where the tolerance
    /// for the zero an older app leaves here is written down and argued.
    #[serde(default)]
    pub issued_at: u64,
}

/// Change which model a resident's harness runs from now on.
///
/// Signed, and neither of the two reasons already written down here is the
/// one that applies. It is not irreversibility, which is what [`Compact`]
/// rests on — one more tap puts the old model back. And it is not that it
/// changes what a resident does or what it costs, which describes `chat`
/// exactly, and `chat` is deliberately unsigned. The argument that holds is
/// that `chat` spends at the configured rate and this reconfigures the rate:
/// a standing change to the terms every later turn runs under, nearer to a
/// [`Launch`] fixing which harness a resident is than to sending it a
/// message. It is durable as well — the choice is stored with the resident's
/// record and re-applied on every relaunch — and durable configuration set
/// from a phone is signed everywhere else here.
///
/// **Two meanings of "model" sit side by side in this struct.** `model_id`
/// is the *resident*, as it is in every other action; `harness_model` is the
/// AI model its harness is to run. The two namespaces have been reversed in
/// this codebase before, which is why nothing new is called `model`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetHarnessModel {
    pub model_id: String,
    /// In the harness's own vocabulary, and never translated on the way: one
    /// harness offers aliases and reports full ids, so a value mapped between
    /// the two would be a guess signed as a decision.
    pub harness_model: String,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// Freshness is the half of replay defence a nonce was never doing: the
    /// signature says who wrote the command and that nothing changed it, and
    /// says nothing at all about when. Read by
    /// [`crate::freshness::check_issued_at`], which is also where the tolerance
    /// for the zero an older app leaves here is written down and argued.
    #[serde(default)]
    pub issued_at: u64,
}

/// Answer an approval the resident is waiting on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalResponse {
    pub model_id: String,
    pub request_id: String,
    /// Which durable request this response targets. Older phones only answer
    /// harness permission prompts, so omission retains that interpretation.
    #[serde(default)]
    pub target_kind: ApprovalTargetKind,
    /// Deliberately an open string and not a closed set. A word this server
    /// cannot read is a malfunction, not a decision: it is acknowledged as
    /// `invalid` and the card stays pending, so the operator can still answer.
    /// Refusing it here would replace an answerable card with silence.
    pub decision: String,
    /// Read only on an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    /// A note about the whole card, on a card that asked more than one
    /// question. Its own field and not part of `reply`, because `reply` is a
    /// single joined string that the harness adapters take apart at `", "` to
    /// work out which tapped label answered which question: a sentence riding
    /// in there is cut at its commas, and any fragment equal to an option's
    /// label is filed as a choice the operator never made. A field of its own
    /// is the only carriage that cannot be confused with an answer.
    ///
    /// Absent on a card that asked one question — that card has a field per
    /// question already — and absent when nothing was written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The harness's own "don't ask again" offer, carried back unread: the
    /// control plane forwards only an offer equal to one the request itself
    /// made, and comparing it means holding the shape that was sent rather
    /// than a reading of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<serde_json::Value>,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// Freshness is the half of replay defence a nonce was never doing: the
    /// signature says who wrote the command and that nothing changed it, and
    /// says nothing at all about when. Read by
    /// [`crate::freshness::check_issued_at`], which is also where the tolerance
    /// for the zero an older app leaves here is written down and argued.
    #[serde(default)]
    pub issued_at: u64,
}

/// The distinct approval request classes carried by one signed response.
///
/// A write grant is the only non-harness subtype. Keeping the subtype in the
/// signature prevents a harness permission answer from being re-kinded into a
/// filesystem grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalTargetKind {
    #[default]
    HarnessPermission,
    WriteGrant,
}

/// Ask the harness adapter to cooperatively cancel one native run.
///
/// This action is parsed as a closed signed contract here. Its handler also
/// requires a current generation and persisted measured per-agent capability
/// before it can reach an adapter route.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelNative {
    pub model_id: String,
    pub native_generation: u64,
    /// When the phone signed this, in milliseconds since the epoch.
    #[serde(default)]
    pub issued_at: u64,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
}

/// Start a resident in a directory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub path: String,
    /// Absent creates nothing.
    #[serde(default)]
    pub create: bool,
    /// Which harness this launch starts. Defaulted rather than required: a
    /// phone built before this field existed signs a payload without it, and
    /// the harness it meant is the only one that existed.
    #[serde(default, skip_serializing_if = "crate::harness::Harness::is_default")]
    pub harness: crate::harness::Harness,
    /// Display name requested for the new resident, when supplied by a newer
    /// phone. Older phones omit it and remain valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Who serves the model, as a word. A string rather than
    /// [`crate::harness::Provider`] so that a word this build does not know
    /// reaches the launch path and is refused there with a reason, rather than
    /// failing to parse at the boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The model to start the session on, in the provider's own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_model: Option<String>,
    /// Whether this resident may coordinate messages to other residents.
    #[serde(default, skip_serializing_if = "is_false")]
    pub coordinator: bool,
    /// Whether this resident may spawn child residents.
    #[serde(default, skip_serializing_if = "is_false")]
    pub can_spawn: bool,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// Freshness is the half of replay defence a nonce was never doing: the
    /// signature says who wrote the command and that nothing changed it, and
    /// says nothing at all about when. Read by
    /// [`crate::freshness::check_issued_at`], which is also where the tolerance
    /// for the zero an older app leaves here is written down and argued.
    #[serde(default)]
    pub issued_at: u64,
}

fn is_false(flag: &bool) -> bool {
    !*flag
}

/// Bring a stopped session back on its own transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resume {
    pub model_id: String,
    /// An optional first message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// Freshness is the half of replay defence a nonce was never doing: the
    /// signature says who wrote the command and that nothing changed it, and
    /// says nothing at all about when. Read by
    /// [`crate::freshness::check_issued_at`], which is also where the tolerance
    /// for the zero an older app leaves here is written down and argued.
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
    /// Freshness is the half of replay defence a nonce was never doing: the
    /// signature says who wrote the command and that nothing changed it, and
    /// says nothing at all about when. Read by
    /// [`crate::freshness::check_issued_at`], which is also where the tolerance
    /// for the zero an older app leaves here is written down and argued.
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

/// Reads a nonce, refusing an empty one. Every signed action but [`Preview`]
/// reads its nonce through this.
///
/// An empty nonce spends nothing in either daemon's nonce log, so a command
/// carrying one would pass both single-use checks and could be replayed for
/// the whole freshness window. Refusing it here makes it a parse failure,
/// which `classify` files as `Malformed`: the refusal carries no nonce, and
/// the parse runs before the spend, so nothing is burned.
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
    #[serde(default)]
    pub issued_at: u64,
}

/// Approve a staged deploy.
///
/// The outer signature — verified at the same boundary and by the same
/// device identity key as every other [`SignedAction`] — covers exactly these
/// five fields. `deploy_sig` is a wholly separate, *inner* signature: by the
/// device's own deploy-signing key, enrolled through [`DeployEnroll`], over
/// [`crate::update::deploy_inner_string`]`(request_id, bundle_sha256,
/// serial)` — a canonical string the verifying updater reconstructs from its
/// own staging record, never from these fields as a device sent them. This
/// boundary verifies only the outer signature; `deploy_sig` travels through
/// unread and unverified here, exactly as every other field does — see
/// [`crate::update::deploy_inner_string`]'s own doc comment for why a
/// verifier must never read the inner three values back out of a payload
/// like this one to feed into it.
///
/// The wire tag for this variant is `"deploy"`, not `"deploy_response"`: the
/// frame kind that carries it is [`crate::update::DEPLOY_RESPONSE`], one of
/// six words on the `update` channel, while this is a member of the outer
/// signed-action set. The two vocabularies were never unified and the
/// mismatch is deliberate, matching
/// `crates/tunel-updated/src/verify.rs`'s `DEPLOY_ACTION` and the shape
/// [`crate::update::DeployResponseInner`] documents — a caller comparing
/// [`SignedAction::name`] against a frame's `kind` for this variant must
/// account for that difference rather than assume the two always agree, the
/// way they do for every other variant here.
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
    /// Freshness is the half of replay defence a nonce was never doing: the
    /// signature says who wrote the command and that nothing changed it, and
    /// says nothing at all about when. Read by
    /// [`crate::freshness::check_issued_at`], which is also where the tolerance
    /// for the zero an older app leaves here is written down and argued.
    #[serde(default)]
    pub issued_at: u64,
}

/// Register this device's deploy-signing public key, so a later [`Deploy`]'s
/// inner signature has a key pinned to verify against. Signed by the same
/// enrolled identity key as every other [`SignedAction`] — the binding
/// [`crate::update::deploy_inner_string`]'s doc comment says the whole inner
/// layer rests on: a `deploy_pub` registered from an unsigned or wrongly
/// verified enrollment is a key nothing ties to an enrolled device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeployEnroll {
    pub deploy_pub: String,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// Freshness is the half of replay defence a nonce was never doing: the
    /// signature says who wrote the command and that nothing changed it, and
    /// says nothing at all about when. Read by
    /// [`crate::freshness::check_issued_at`], which is also where the tolerance
    /// for the zero an older app leaves here is written down and argued.
    #[serde(default)]
    pub issued_at: u64,
}

/// Take an enrolled device's access away, completely.
///
/// **Two devices are involved and they are not the same one.** The signature
/// over these bytes belongs to the *requester* — the phone in the operator's
/// hand — and `device_id` names the *target*, the device being removed. That
/// is the opposite of every other action here, where the target is the
/// resident the sending device is acting on; a reader who assumes the two
/// match will write a boundary that refuses every real revoke.
///
/// **`device_id` is the target and it lives inside the signature**, which is
/// the whole reason this is signed rather than authenticated by the session
/// alone. Read from the frame envelope instead, an approval the operator gave
/// for one device could be re-aimed at another in transit — including at the
/// phone they are holding.
///
/// Note the namespace: `device_id` here is an *enrolled device*, not a
/// resident. Every other action's `model_id` is a resident. Nothing in this
/// module is ever the AI model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeDevice {
    /// The device to remove — never the sender.
    pub device_id: String,
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// Freshness is the half of replay defence a nonce was never doing: the
    /// signature says who wrote the command and that nothing changed it, and
    /// says nothing at all about when. Read by
    /// [`crate::freshness::check_issued_at`], which is also where the tolerance
    /// for the zero an older app leaves here is written down and argued.
    #[serde(default)]
    pub issued_at: u64,
}

/// Ask what the account behind each harness has used of its usage limits.
///
/// Signed, though nothing is written and nothing is destroyed: answering it
/// makes the server **start harness processes** — one per harness, in a
/// dedicated empty directory, killed at a deadline — and starting a process is
/// what the signed set is for. A read that is answered by creating processes
/// is not a read in the sense `browse` and `read` are.
///
/// It names nothing. There is no target to sit inside the signature; what the
/// signature buys here is freshness and single use, so a captured payload
/// cannot be replayed into a stream of harness starts. The nonce is therefore
/// required and refused empty: an empty one spends nothing, and a command that
/// spends nothing is not single-use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageLimits {
    #[serde(deserialize_with = "deserialize_nonempty_nonce")]
    pub nonce: String,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// Read by [`crate::freshness::check_issued_at`], as for every other
    /// signed action.
    #[serde(default)]
    pub issued_at: u64,
}

/// Ask which models one harness row offers to launch on.
///
/// Signed for the reason [`UsageLimits`] is: answering the Codex row starts a
/// harness process under the operator's own credentials to ask it, and
/// unsigned, a captured frame would be a replayable stream of harness starts.
/// The nonce is therefore required and refused empty, and the answer is
/// correlated by it.
///
/// The row is named the way [`Launch`] names it — a harness, and a provider in
/// the provider's own word — so a row the launch screen can start is a row it
/// can ask about. Both default, and the Claude Code row is the one that names
/// neither.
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

/// Mint a viewer URL for a file inside a resident's own working directory.
///
/// The URL a preview mints is a bearer credential — whoever holds it can read
/// the file it names, without the Noise session a `read` answer already rides
/// — which is why this joins the signed set rather than travelling like
/// `read` on the strength of the link alone.
///
/// `nonce` is optional, unlike every other action here: a preview mints a URL
/// rather than acknowledging a command run against the resident, so there is
/// no in-flight request for a correlation token to match up with. Still read
/// from inside the signature like every other field, so a phone that does
/// send one is free to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    pub model_id: String,
    pub path: String,
    /// Accepted and ignored. It once asked for a previewed page's own
    /// scripts to run; a preview is now only ever a PDF, which has no such
    /// state. The field stays because this struct refuses unknown fields and
    /// an installed app that predates the change still signs it: removing it
    /// would turn that app's every preview into a refused signature.
    #[serde(default)]
    pub scripts: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    /// When the phone signed this, in milliseconds since the epoch.
    ///
    /// Freshness is the half of replay defence a nonce was never doing: the
    /// signature says who wrote the command and that nothing changed it, and
    /// says nothing at all about when. Read by
    /// [`crate::freshness::check_issued_at`], which is also where the tolerance
    /// for the zero an older app leaves here is written down and argued.
    #[serde(default)]
    pub issued_at: u64,
}

/// Open a resident's app: start its process and relay a port to it.
///
/// Signed because it starts a process with write authority over a folder.
/// `screen` is the phone's app-screen id, 128 random bits in hex, made once
/// when the operator opens an app and reused by every automatic reopen of that
/// screen, so a late `close_app` from an older screen cannot stop a newer one.
///
/// The nonce is required and refused empty, though the field is an `Option`
/// like [`Preview`]'s: the answer echoes it, and an absent one would make the
/// open both unanswerable and replayable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenApp {
    pub model_id: String,
    pub path: String,
    pub screen: String,
    #[serde(deserialize_with = "deserialize_required_nonce")]
    pub nonce: Option<String>,
    /// When the phone signed this, in milliseconds since the epoch.
    #[serde(default)]
    pub issued_at: u64,
}

fn deserialize_required_nonce<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_nonempty_nonce(deserializer).map(Some)
}

/// One signed command, read from the bytes the signature covers.
///
/// Tagged by `action` on the wire. Each variant's fields are closed, so a
/// payload signed for one action carries nothing a handler for another could
/// read — the handler still compares [`SignedAction::name`] against the kind
/// it was reached by, because a payload signed for one action must not be
/// re-kinded into another. [`Deploy`]'s own doc comment is the one exception
/// to "against the kind": that comparison needs a translation for it, not an
/// equality.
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
}

/// Begin a bounded dictation upload. Signed because this admits memory and
/// inference work; subsequent audio uses a separate single-session capability.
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

/// The phone's answer to a root request. `root_sig` is the inner signature
/// under the deploy key, present on an approval and absent on a decline.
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
    /// Reads a command from the exact bytes a signature covers.
    ///
    /// The signed string is parsed directly rather than through a
    /// `serde_json::Value`, so a field written twice is refused instead of
    /// silently resolving to the last one. Two different targets under one
    /// signature is not a command.
    pub fn from_payload_str(payload: &str) -> Result<Self, ActionError> {
        serde_json::from_str(payload).map_err(|source| ActionError::Malformed {
            reason: classify(payload, &source),
            source,
        })
    }

    /// Reads a command from a signed envelope — `{"payload": …, "sig": …}` —
    /// by taking the payload string out of it.
    ///
    /// This verifies nothing. The caller establishes that the signature is
    /// good over that same string; see [`crate::identity::verify_body`].
    pub fn from_signed_body(body: &serde_json::Value) -> Result<Self, ActionError> {
        let payload = body
            .get("payload")
            .and_then(|p| p.as_str())
            .ok_or(ActionError::NoPayload)?;
        Self::from_payload_str(payload)
    }

    /// The wire word for this action, for comparing against the frame kind
    /// that carried it.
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
        }
    }

    /// When the device says it signed this command, in milliseconds since the
    /// epoch — the value [`crate::freshness::check_issued_at`] judges.
    ///
    /// Answered by matching rather than by a shared field, for the reason
    /// [`SignedAction::nonce`] is: each variant is a closed struct and a field
    /// hoisted into the enum would be a field outside the per-action schema
    /// that `deny_unknown_fields` is enforcing.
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
        }
    }

    /// The token that correlates this command with its acknowledgement. Every
    /// action but [`Preview`] carries one; it is not replay defence. A preview
    /// with no nonce reads as an empty correlation token rather than a
    /// missing one — there is no acknowledgement for it to correlate with.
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
        }
    }
}
