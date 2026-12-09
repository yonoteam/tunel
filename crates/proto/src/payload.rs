//! The bodies the server sends a device, as one set of types both crates use.
//!
//! The outgoing kinds are the constants declared in this module:
//! acknowledgements, a directory listing, the heartbeat, the activity map, a
//! resident's exit, the per-device notification echo, a refused command, the
//! three answers to a file explorer inside a conversation (a listing, a window
//! of one file's text, and a minted preview token), the two answers about the
//! devices enrolled on the server, and the answer reporting how much of each
//! harness's usage limits the account has used. Each was once built with
//! `serde_json::json!` at its construction site and read on the phone by
//! casting, so its shape was stated only by two places that happened to
//! agree. This module states each shape once.
//!
//! ## Bodies are typed above rejoin, and the envelope stays untyped
//!
//! [`crate::frame::Frame`] stays an envelope with an untyped body,
//! deliberately. The trace store rewrites bodies of every kind: a record too
//! large to deliver is replaced by a marker, and a record too large for one
//! frame is cut into pieces carrying `{"chunk": …}` that rejoin whatever kind
//! they belong to. If `Frame` were a discriminated union over these types,
//! every piece would be either an invalid instance of its kind or a second
//! "piece" kind passed through the delivery ring, the per-session high-water
//! mark and the broadcast gate. That code infers that a frame is new from its
//! sequence number, which has already caused three defects that silently
//! dropped records.
//!
//! So these types are read *above* rejoin, and [`ServerPayload::from_frame`]
//! refuses a piece with a named error rather than an obscure `serde` failure.
//! A reader that receives [`PayloadError::Piece`] is applied before rejoin.
//!
//! ## Strictness follows authority, and none of these bodies is signed
//!
//! A signed payload is closed (see [`crate::action`]) because a field the
//! signer wrote and the server ignored changes the meaning of what was signed.
//! Nothing here is signed: these bodies are the server describing itself to a
//! device that has already authenticated the session. So the read path's rule
//! applies, in three parts:
//!
//! * **A present field of the wrong type is refused.** The defects this rule
//!   prevents had that shape: a field of the wrong type read through a
//!   default and acted on, with no visible failure.
//! * **An absent field is accepted**, which lets a field be added without a
//!   version bump. A version bump means a phone that shows nothing until the
//!   operator force-closes it. A field is required only where its absence
//!   makes the frame unusable: a correlation token that would match nothing,
//!   or the single field that *is* the payload.
//! * **Unknown fields are accepted** everywhere, for the same reason.
//!
//! The three rules do not decide `null`, which is decided field by field. It
//! is refused wherever the server never sends one, because a null comes from
//! a sender this server does not understand, not from an older one. It is
//! accepted only where the server writes one deliberately: a listing's
//! `parent` at the root, a chat ack's `reason` when there is none, a
//! resident's exit `code` when its connection closed without reporting one, a
//! device row's `note`, and a revoke ack's `reason` on success.
//! The private function `absent_or_typed` makes the distinction expressible.
//!
//! ## The writer and the reader differ in strictness on purpose
//!
//! These types are the **writer's** statement of the wire. The client's
//! validators (`pwa/src/frame-body.ts`) are the **reader's**, and the two
//! deliberately differ on two fields. A field-by-field comparison of the two
//! languages, a conformance-vector generator especially, must encode this
//! difference rather than report it:
//!
//! * [`Heartbeat::t`] is **required here**, and the client's `parseHeartbeat`
//!   **cannot fail**. This server writes every heartbeat with a `t`, so a beat
//!   without one comes from a sender it does not have. The reader must never
//!   refuse a beat: what shows the kill switch is still reachable is that the
//!   frame arrived, not what it said. A reader that refused a beat would also
//!   suppress the "kill switch may be down" warning, and nothing would turn
//!   red.
//! * [`ChatAck::delivered`] is **strictly boolean here** and is **not read**
//!   by the client's `parseAck`, which reads only the correlation and the
//!   result.
//!
//! For conformance vectors, **a must-reject exemplar belongs to one side.**
//! These two fields have no shared one, because a body that must be refused
//! here is one the client must accept. A single exemplar list for both
//! languages would assert a defect.
//!
//! ## Round-tripping is part of the contract
//!
//! Each type serializes to exactly the bytes its construction site builds,
//! including which keys are omitted and which are written as an explicit
//! null. A type that parsed the wire but emitted a different shape would
//! change the protocol the first time a handler was ported onto it, so the
//! tests assert the bytes rather than the fields.

use crate::frame::Frame;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

/// The frame kinds this module types. Declared once so that a ported handler
/// cannot misspell one, and so a conformance-vector generator reads these
/// constants rather than a copy kept in step by hand.
pub const STOP_ACK: &str = "stop_ack";
pub const RESUME_ACK: &str = "resume_ack";
pub const FORGET_ACK: &str = "forget_ack";
pub const CHAT_ACK: &str = "chat_ack";
pub const LAUNCH_ACK: &str = "launch_ack";
pub const LISTING: &str = "listing";
pub const HEARTBEAT: &str = "heartbeat";
pub const MODELS: &str = "models";
pub const RESIDENT_EXITED: &str = "resident_exited";
pub const APPROVAL_ACK: &str = "approval_ack";
pub const NOTIFY_STATE: &str = "notify_state";
pub const REFUSED: &str = "refused";
pub const FILE_LISTING: &str = "file_listing";
pub const FILE_WINDOW: &str = "file_window";
pub const FOUND_TRANSCRIPT: &str = "found_transcript";
pub const PREVIEW_READY: &str = "preview_ready";
pub const PREVIEW_REFUSED: &str = "preview_refused";
pub const COMPACT_ACK: &str = "compact_ack";
pub const HARNESS_MODEL_ACK: &str = "harness_model_ack";
/// Request, device to control plane, on `control`, signed: list the models one
/// harness row offers at launch. Answered by [`LAUNCH_MODELS_ANSWER`].
pub const LAUNCH_MODELS: &str = "launch_models";
pub const LAUNCH_MODELS_ANSWER: &str = "launch_models_answer";
pub const DEVICE_LIST: &str = "device_list";
pub const REVOKE_ACK: &str = "revoke_ack";
pub const FORGET_MANY_ACK: &str = "forget_many_ack";
pub const CANCEL_NATIVE_ACK: &str = "cancel_native_ack";
pub const USAGE_LIMITS: &str = "usage_limits";
pub const CLOSE_APP: &str = "close_app";
pub const APP_READY: &str = "app_ready";
pub const APP_REFUSED: &str = "app_refused";
pub const RENAME_DEVICE: &str = "rename_device";
pub const RENAME_REFUSED: &str = "rename_refused";
/// A device asking which strings in a resident's messages name a file.
/// Answered by [`RESOLVE_PATHS_ANSWER`].
pub const RESOLVE_PATHS: &str = "resolve_paths";
pub const RESOLVE_PATHS_ANSWER: &str = "resolve_paths_answer";
/// Read hidden finished native children, either as one page below a parent or
/// as authoritative rows for a bounded id list.
pub const FINISHED_CHILDREN: &str = "finished_children";
pub const FINISHED_CHILDREN_ANSWER: &str = "finished_children_answer";
/// Request, device to control plane, on `control`, signed: one part of a
/// whole-file save ([`crate::action::WriteFile`]). Each part is answered by
/// [`FILE_WRITE`].
pub const WRITE_FILE: &str = "write_file";
/// The answer to one part of a `write_file`, sent to the asking device alone.
pub const FILE_WRITE: &str = "file_write";
/// The control plane could not carry out a command a device sent and has no
/// answer of that command's own to give. Sent to the asking device alone,
/// correlated by the command's nonce. See [`RequestRefused`].
pub const REQUEST_REFUSED: &str = "request_refused";

/// The longest a device name may be, in characters, after trimming.
pub const DEVICE_NAME_MAX: usize = 32;

/// Why a frame could not be read as the body it claimed to be.
#[derive(Debug, thiserror::Error)]
pub enum PayloadError {
    /// The frame is one piece of a split record. Only whole records are read,
    /// as the module documentation explains.
    #[error("a {expected:?} body cannot be read from piece {part:?} of a split record")]
    Piece {
        expected: &'static [&'static str],
        part: Option<u32>,
    },
    #[error("a {expected:?} body cannot be read from a {actual:?} frame")]
    WrongKind {
        expected: &'static [&'static str],
        actual: String,
    },
    #[error("a {expected:?} frame carried no body")]
    NoBody { expected: &'static [&'static str] },
    /// A field was absent where required, or present with the wrong type.
    /// The `serde` message names the field, which is safe to log because this
    /// server builds these bodies, unlike a signed payload, where an unknown
    /// field's name is the sender's bytes.
    #[error("{source}")]
    Malformed {
        expected: &'static [&'static str],
        #[source]
        source: serde_json::Error,
    },
    /// A field used for matching arrived empty. Depending on how the reader
    /// looks it up, it then matches nothing or everything, and either result
    /// is worse than a refusal.
    #[error("{field} is present but empty, so it correlates with nothing")]
    Empty { field: &'static str },
    /// A field is present, non-empty and of the right JSON type, but fails a
    /// constraint the type cannot express, such as a hash of the wrong length.
    /// [`PayloadError::Empty`] is for a missing value rather than a malformed
    /// one, and [`PayloadError::Malformed`] reports a `serde` failure rather
    /// than a check the payload runs on itself.
    #[error("{field} is present but not {want}")]
    Invalid {
        field: &'static str,
        want: &'static str,
    },
}

/// One server-to-device body.
///
/// The kind list is a constant on the type rather than an argument, so
/// reading a body states which frame kinds it may come from. It is a list
/// only because three kinds share one shape ([`CommandAck`]).
pub trait ServerPayload: Serialize + Sized + for<'de> Deserialize<'de> {
    const KINDS: &'static [&'static str];

    /// Field checks `serde` cannot express, such as emptiness, which concerns
    /// a value rather than a type.
    fn check(&self) -> Result<(), PayloadError> {
        Ok(())
    }

    /// The body to put in a frame. Serialization cannot fail, because every
    /// field of every type here is plain JSON data. This is the one `expect`
    /// that states it, instead of one at each construction site.
    fn to_body(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("a server payload is plain JSON data")
    }

    /// Reads a body alone, for a caller that has already checked its kind.
    fn from_body(body: &serde_json::Value) -> Result<Self, PayloadError> {
        let parsed = Self::deserialize(body).map_err(|source| PayloadError::Malformed {
            expected: Self::KINDS,
            source,
        })?;
        parsed.check()?;
        Ok(parsed)
    }

    /// Reads a body from the whole record that carried it.
    ///
    /// The piece check comes first on purpose: a piece of a split record is
    /// `{"chunk": …}` whatever kind it belongs to, so without the check a
    /// reader applied before rejoin would report a confusing missing field
    /// instead of the fact that it holds only part of a record.
    fn from_frame(frame: &Frame) -> Result<Self, PayloadError> {
        if frame.part.is_some() || frame.parts.is_some() {
            return Err(PayloadError::Piece {
                expected: Self::KINDS,
                part: frame.part,
            });
        }
        if !Self::KINDS.contains(&frame.kind.as_str()) {
            return Err(PayloadError::WrongKind {
                expected: Self::KINDS,
                actual: frame.kind.clone(),
            });
        }
        let body = frame.body.as_ref().ok_or(PayloadError::NoBody {
            expected: Self::KINDS,
        })?;
        Self::from_body(body)
    }
}

/// Absent, or present with the right type, but never `null`.
///
/// `#[serde(default)]` alone would read an explicit null as absent, and the
/// two mean different things on this wire. Absence comes from an older server
/// that predates the field. A null in a field this server either always
/// writes or omits comes from a sender using a shape this server does not
/// have. With `#[serde(default)]`, this function is called only when the key
/// is present, and the inner type's refusal of null performs the check.
///
/// Used only on optional fields. Where the server writes a deliberate null (a
/// listing's `parent`, a chat ack's `reason`, an exit `code`), the field is a
/// plain `Option` and null is a valid value.
pub(crate) fn absent_or_typed<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// For a flag that is omitted rather than written as `false`. Takes a
/// reference because `skip_serializing_if` passes one.
fn is_not_set(flag: &bool) -> bool {
    !*flag
}

/// Refuses an empty correlation token, which could not be matched against
/// the request the device sent.
pub(crate) fn non_empty(field: &'static str, value: &str) -> Result<(), PayloadError> {
    if value.is_empty() {
        return Err(PayloadError::Empty { field });
    }
    Ok(())
}

/// The answer to a `stop`, a `resume` or a `forget`: one shape under three
/// kinds, because all three carry the same three fields.
///
/// `result` is an open string rather than a closed set. The words differ per
/// kind (a stop answers `stopped` or `interrupted`, a forget answers
/// `removed`), and a device that does not recognise a word still receives an
/// acknowledgement that clears the pending request, which a refusal would not
/// give it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandAck {
    /// The session this answers. Always written, and accepted absent on read.
    #[serde(default)]
    pub model_id: String,
    /// Matches this answer to the device's request. Not a replay defence.
    pub nonce: String,
    #[serde(default)]
    pub result: String,
}

impl ServerPayload for CommandAck {
    const KINDS: &'static [&'static str] = &[STOP_ACK, RESUME_ACK, FORGET_ACK];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("nonce", &self.nonce)
    }
}

/// A cooperative cancellation outcome correlated with one native run.
///
/// `result` is open like [`CommandAck::result`], so an older reader can still
/// clear the pending request on a result word it does not interpret. The
/// generation is required: an acknowledgement for an earlier activation must
/// not settle a later one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelNativeAck {
    pub model_id: String,
    pub native_generation: u64,
    pub nonce: String,
    pub result: String,
}

impl ServerPayload for CancelNativeAck {
    const KINDS: &'static [&'static str] = &[CANCEL_NATIVE_ACK];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("nonce", &self.nonce)
    }
}

/// The result for one requested resident in a bulk forget acknowledgement.
///
/// `result` stays open so a newer server can add a refusal word without
/// making an older phone lose the correlation for the whole request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgetManyResult {
    pub model_id: String,
    pub result: String,
}

/// Per-resident outcomes for one signed bulk-forget request, in request order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgetManyAck {
    pub nonce: String,
    pub results: Vec<ForgetManyResult>,
}

impl ServerPayload for ForgetManyAck {
    const KINDS: &'static [&'static str] = &[FORGET_MANY_ACK];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("nonce", &self.nonce)
    }
}

/// Whether a typed message reached the resident, and why not when it did not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatAck {
    #[serde(default)]
    pub model_id: String,
    pub nonce: String,
    /// Absent reads as not delivered, the
    /// safe default: a message the device wrongly shows as delivered is text
    /// the operator has lost.
    #[serde(default)]
    pub delivered: bool,
    /// Written as an explicit null when a chat was delivered, so this is a
    /// plain `Option` and is serialized rather than skipped.
    #[serde(default)]
    pub reason: Option<String>,
}

impl ServerPayload for ChatAck {
    const KINDS: &'static [&'static str] = &[CHAT_ACK];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("nonce", &self.nonce)
    }
}

/// The answer to a `launch`: an id when a resident started, a displayable
/// reason when none did. Each case writes only its own key and never writes
/// the other as null, so both are skipped when absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchAck {
    pub nonce: String,
    #[serde(default)]
    pub result: String,
    /// Present only when a resident started. A launch names no session until
    /// one exists, so this ack, unlike the others, cannot carry the id in its
    /// envelope.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub model_id: Option<String>,
    /// Present only on a refusal.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub reason: Option<String>,
}

impl ServerPayload for LaunchAck {
    const KINDS: &'static [&'static str] = &[LAUNCH_ACK];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("nonce", &self.nonce)
    }
}

/// One directory offered as a place to launch.
///
/// All three fields are required: an entry with a missing field renders a
/// row claiming an undefined number of sessions, so a listing with one bad
/// row is refused whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    /// Advisory occupancy; a launch rechecks it under the registry lock.
    pub sessions: u64,
    /// Directory mtime in ms since the epoch, or 0 when stat fails.
    pub modified: u64,
}

/// Closed refusal words for choosing a launch folder. Error prose remains on
/// the wire for older clients and for details unknown to a newer client.
pub mod browse_refusal {
    pub const OUTSIDE: &str = "outside";
    pub const MISSING: &str = "missing";
    pub const NOT_A_FOLDER: &str = "not_a_folder";
    pub const UNREADABLE: &str = "unreadable";
    pub const NOT_SET_UP: &str = "not_set_up";
    pub const BUSY: &str = "busy";
    pub const ALL: &[&str] = &[OUTSIDE, MISSING, NOT_A_FOLDER, UNREADABLE, NOT_SET_UP, BUSY];
}

/// One directory as shown to a device choosing where to launch, and, on the
/// same kind, the answer to a failed browse.
///
/// A failed browse omits `root` and `here_sessions`, so requiring either
/// would refuse every browse failure, the answer the operator most needs to
/// see. Both are therefore optional, and the type cannot express that a
/// successful listing carries both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    #[serde(default)]
    pub path: String,
    /// `None` at the root, so the app offers no way up without computing
    /// containment itself. Written as an explicit null, so this is a plain
    /// `Option`.
    #[serde(default)]
    pub parent: Option<String>,
    /// The resolved root used to render breadcrumbs. Absent on a failure.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub root: Option<String>,
    /// How many residents are working in the listed directory itself, as
    /// opposed to `entries`, which count children. Absent on a failure.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub here_sessions: Option<u64>,
    #[serde(default)]
    pub entries: Vec<Entry>,
    /// Why the browse failed, when it did.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub error: Option<String>,
    /// A refusal word. Absent on success and from older servers.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub reason: Option<String>,
    /// The browse this answers. A device that sent no nonce receives none: an
    /// invented one would match no request the device made.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub nonce: Option<String>,
}

impl ServerPayload for Listing {
    const KINDS: &'static [&'static str] = &[LISTING];
}

/// The liveness signal the app uses to show whether the kill switch is
/// reachable.
///
/// `t` is required: absent fields are accepted only for a server that
/// predates them, and no server predates this body's only field.
///
/// **A reader must not make delivery of the heartbeat conditional on parsing
/// it.** What shows the control plane is alive is that the frame arrived, not
/// what it said. A validator that dropped an unreadable heartbeat would also
/// suppress the "kill switch may be down" warning, and nothing would turn
/// red, which is the failure this system most needs to avoid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heartbeat {
    /// Server clock, ms since the epoch.
    pub t: u64,
}

impl ServerPayload for Heartbeat {
    const KINDS: &'static [&'static str] = &[HEARTBEAT];
}

/// A label is one short path
/// component, not a path or free text.
pub const MAX_NATIVE_TASK_LABEL_BYTES: usize = 64;

pub fn valid_native_task_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= MAX_NATIVE_TASK_LABEL_BYTES
        && label.as_bytes()[0].is_ascii_alphanumeric()
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn task_label<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    let label = String::deserialize(de)?;
    if valid_native_task_label(&label) {
        Ok(Some(label))
    } else {
        Err(serde::de::Error::custom("invalid native task label"))
    }
}

/// One resident on the activity map.
///
/// `state` is an open string, not a closed set. Independent residents use the
/// control plane's lifecycle words, and native residents use their normalized
/// native lifecycle. This crate's dependencies are deliberately few and under
/// audit, and a state word this reader does not recognise comes from a newer
/// server, which the leniency rule accepts rather than refusing a whole
/// session list.
///
/// The words are **kebab-case** (`handed-off`, `handing-off`, `cancelled`),
/// not the snake_case of the `tunel` record subtypes. The two namespaces have
/// been confused here before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRow {
    pub id: String,
    pub state: String,
    /// Hideable direct native children, including completed, failed and cancelled.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub finished_children: u32,
    /// Failed direct children included in `finished_children`.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub failed_children: u32,
    /// Opaque deterministic digest of the top-level resident's hideable tree.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub finished_generation: Option<String>,
    /// When the resident was last active, not when its state was last
    /// written. The map shows this time.
    pub last_activity: u64,
    /// The workspace associated with this row. For native residents this is
    /// their authenticated owner's workspace for grouping, not a claim about
    /// the native process's cwd or file root.
    #[serde(default)]
    pub dir: String,
    #[serde(default)]
    pub created_at: u64,
    /// The operator-facing resident name, when one is known.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<String>,
    /// Stable opaque identity of the workspace containing this resident.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_id: Option<String>,
    /// Short display label for this resident's workspace.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_label: Option<String>,
    /// Immediate resident parent, if this resident was spawned by another.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub parent_id: Option<String>,
    /// Whether this is an operator-launched, Tunel-spawned, or native resident.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub origin: Option<ResidentOrigin>,
    /// Capabilities granted to this resident at launch.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub capabilities: Option<ResidentCapabilities>,
    /// Whether this record is an independent process or a child owned by a
    /// harness-native run.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub execution_kind: Option<ExecutionKind>,
    /// The independent resident whose authenticated execution tree owns this
    /// work. This is routing and authority metadata, not a claim of local
    /// process containment.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub execution_owner_id: Option<String>,
    /// The independent resident whose authenticated principal authorizes this
    /// work.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub authority_owner_id: Option<String>,
    /// Positive scope evidence for a native resident. Missing means unknown;
    /// it must not be inferred from ancestry.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub execution_scope: Option<NativeExecutionScope>,
    /// The native lifecycle. Native rows also publish this value in `state`,
    /// whose open-string contract lets older readers preserve the new words.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub native_state: Option<NativeState>,
    /// Verified task identity for display only; never a routing or authority key.
    #[serde(
        default,
        deserialize_with = "task_label",
        skip_serializing_if = "Option::is_none"
    )]
    pub native_task_label: Option<String>,
    /// The activation generation which fences native inputs and outcomes.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub native_generation: Option<u64>,
    /// Independently measured controls and file-root truth. Missing means no
    /// native capability has been measured.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub native_capabilities: Option<NativeCapabilities>,
    /// Present only where there is something to explain, so readers do not
    /// have to handle a field almost no row carries.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub reason: Option<String>,
    /// How many requests this resident is blocked on. Omitted rather than
    /// sent as zero: a zero on every row would change the bytes of every
    /// existing activity map and exemplar, and the map is published only when
    /// its bytes change.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub pending_approvals: Option<u64>,
    /// The resident's harness, so the map can show it without opening the
    /// session.
    #[serde(default, skip_serializing_if = "crate::harness::Harness::is_default")]
    pub harness: crate::harness::Harness,
    /// The service serving this resident's model, when it is not the
    /// harness's own vendor. Omitted on every other row, so their bytes do not
    /// change.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub provider: Option<crate::harness::Provider>,
    /// How full this resident's context is, as a whole percentage.
    ///
    /// Omitted rather than sent as zero, for the reason given on
    /// `pending_approvals`: a field present on every row would change the
    /// bytes of every existing map, and the map is published only when its
    /// bytes change. Absent means not reported, which differs from zero and
    /// is drawn differently: a dash, never an empty ring.
    ///
    /// Deliberately not a `u8`. The harness documents its figure as "0-100+",
    /// so a session past its window must not wrap to a small number.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub context_pct: Option<u16>,
    /// Tokens in use, for the sentence that states them.
    ///
    /// Present with `context_window` absent is a valid state: a harness can
    /// report what it has used without reporting its window size, and then no
    /// percentage can be computed. That state must be distinguishable from a
    /// resident that never reported, because the operator is shown a different
    /// sentence for each, and showing one sentence for the other states
    /// something false. All four context fields absent means nothing was
    /// reported. This field alone means usage was reported without a window.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub context_used: Option<u64>,
    /// The window those tokens are measured against.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub context_window: Option<u64>,
    /// The percentage at which the harness compacts its context, if the
    /// harness reports it.
    ///
    /// Absent for every Codex row: Codex reports how full its context is but
    /// not when it compacts, so the screen omits the line rather than showing
    /// a number the code does not have.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub context_threshold_pct: Option<u16>,
    /// The model this resident's harness reported running, in the harness's
    /// own words, never translated.
    ///
    /// **Not `id`, which identifies the resident.** In this protocol
    /// `model_id` and `models` mean residents. This field is the AI model a
    /// resident runs, and the two namespaces have been confused here before.
    ///
    /// Omitted when not reported, for the reason given on
    /// `pending_approvals`: the map is published only when its bytes change.
    /// The value is stable *between* model switches. One harness reports the
    /// same string on every turn, so the map compares equal and nothing is
    /// published. When the value changes, the change is what the session list
    /// must show.
    ///
    /// Absent means not reported, which differs from any value: a shim older
    /// than this field sends none. The screen shows a sentence saying so
    /// rather than a blank where a model name goes.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub harness_model: Option<String>,
    /// The models this resident's harness offers, in its own vocabulary, so
    /// the picker draws a row per entry.
    ///
    /// Sent rather than derived. `harness_model` alone cannot give this list:
    /// one harness is offered aliases and reports full ids, so a list computed
    /// from the current value would be a guess shown as a fact about what the
    /// operator is paying for.
    ///
    /// May change once in a resident's lifetime: from the fallback the shim
    /// offers at spawn to the catalogue its harness answers with, when the
    /// harness answers one. Otherwise it never changes the map's bytes.
    /// Absent means not reported, and a model switch is then refused rather
    /// than guessed: a resident that offered no list can be sent no model.
    ///
    /// Kept beside [`ModelRow::harness_model_entries`], in the same order,
    /// because the control plane checks a switch against these ids and a
    /// phone older than the entries reads only this list.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub harness_models: Option<Vec<String>>,
    /// The same offered models as [`ModelRow::harness_models`], each with the
    /// name its harness gives it, so the sheet can show a name and send the
    /// id.
    ///
    /// Absent when the resident reported none, which a shim started before
    /// this field existed never does. The phone then shows the ids.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub harness_model_entries: Option<Vec<HarnessModelEntry>>,
    /// Whether a stop for this resident is in progress.
    ///
    /// **Derived for display, and deliberately not another lifecycle state.**
    /// The states are what the record on disk says, and a kill that was
    /// ordered and not yet confirmed is a fact about the process that ordered
    /// it. It must not be written to the record, because if the ordering
    /// process died during the kill, nothing would correct a record saying
    /// the resident is stopping. So it is carried on the row, recomputed on
    /// every publish, and gone when the process that holds it exits.
    ///
    /// Omitted rather than written as `false`, for the reason the other
    /// counts and readings in this struct are omitted: the map's bytes are
    /// compared and asserted on, and almost every row on almost every publish
    /// has no stop in progress. Absent and `false` mean the same, and
    /// `#[serde(default)]` reads both as `false`, so the field has no third
    /// state.
    #[serde(default, skip_serializing_if = "is_not_set")]
    pub stopping: bool,
    /// The cause of a delayed stop, in the words the operator is shown, when
    /// the control plane has observed one.
    ///
    /// Absent is the ordinary case and means nothing: almost every stop
    /// completes in well under a second, and a row that always carried a
    /// sentence would teach the operator to ignore it. It is set only from an
    /// observation (a unit still `deactivating` long after the signal), never
    /// from the fact that a stop was requested.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub stopping_note: Option<String>,
}

/// One model a resident offers: the id a switch sends, and the name to show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessModelEntry {
    /// What a switch sends, as in [`ModelRow::harness_models`].
    pub id: String,
    /// The harness's own name for the model.
    pub label: String,
    /// The model id `id` runs, when the harness says. Omitted rather than
    /// written as `null` when it does not.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub resolved: Option<String>,
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// How a resident entered the registry. The wire spelling is intentionally
/// stable and independent of Rust's variant names. `spawned` is accepted from
/// older registries and phones; new rows use `tunel-spawned`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResidentOrigin {
    Operator,
    #[serde(alias = "spawned")]
    TunelSpawned,
    Native,
    /// A Claude Code process a resident started with a shell command, found
    /// among the unit's processes. Display only: such a row is never a
    /// registry record and carries no control.
    Found,
}

/// Which execution model owns a resident record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionKind {
    #[default]
    Independent,
    Native,
}

/// Measured containment scope for native work. Ancestry alone never promotes
/// unknown or remote execution into an owner-unit guarantee.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NativeExecutionScope {
    OwnerUnit,
    Remote,
    Unknown,
}

/// Normalized lifecycle reported for a native agent activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NativeState {
    Discovered,
    Running,
    Cancelling,
    Completed,
    Cancelled,
    Failed,
    Unknown,
    Detached,
}

impl NativeState {
    pub const ALL: [Self; 8] = [
        Self::Discovered,
        Self::Running,
        Self::Cancelling,
        Self::Completed,
        Self::Cancelled,
        Self::Failed,
        Self::Unknown,
        Self::Detached,
    ];
    pub const fn as_wire(self) -> &'static str {
        match self {
            Self::Discovered => "discovered",
            Self::Running => "running",
            Self::Cancelling => "cancelling",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
            Self::Detached => "detached",
        }
    }
}

#[cfg(test)]
mod native_state_word_tests {
    use super::NativeState;

    #[test]
    fn native_state_words_are_closed() {
        fn classified(state: NativeState) -> bool {
            match state {
                NativeState::Discovered
                | NativeState::Running
                | NativeState::Cancelling
                | NativeState::Completed
                | NativeState::Cancelled
                | NativeState::Failed
                | NativeState::Unknown
                | NativeState::Detached => NativeState::ALL.contains(&state),
            }
        }
        for state in [
            NativeState::Discovered,
            NativeState::Running,
            NativeState::Cancelling,
            NativeState::Completed,
            NativeState::Cancelled,
            NativeState::Failed,
            NativeState::Unknown,
            NativeState::Detached,
        ] {
            assert!(classified(state), "missing {state:?}");
        }
        let mut words = std::collections::BTreeSet::new();
        for state in NativeState::ALL {
            assert!(words.insert(state.as_wire()));
            let json = serde_json::to_string(&state).unwrap();
            assert_eq!(json, format!("\"{}\"", state.as_wire()));
            assert_eq!(serde_json::from_str::<NativeState>(&json).unwrap(), state);
        }
    }
}

/// Measured native interaction and file-root capabilities. Every field is
/// false until that capability has been measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct NativeCapabilities {
    pub direct_input: bool,
    pub cooperative_cancel: bool,
    pub context_usage: bool,
    pub model_selection: bool,
    pub compaction: bool,
    pub file_root: bool,
}

impl<'de> Deserialize<'de> for NativeCapabilities {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct CapabilitiesVisitor;

        impl<'de> Visitor<'de> for CapabilitiesVisitor {
            type Value = NativeCapabilities;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an object of measured native capability booleans")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut value = NativeCapabilities::default();
                let mut seen = [false; 6];
                while let Some(key) = map.next_key::<String>()? {
                    let (slot, flag) = match key.as_str() {
                        "direct_input" => (0, &mut value.direct_input),
                        "cooperative_cancel" => (1, &mut value.cooperative_cancel),
                        "context_usage" => (2, &mut value.context_usage),
                        "model_selection" => (3, &mut value.model_selection),
                        "compaction" => (4, &mut value.compaction),
                        "file_root" => (5, &mut value.file_root),
                        _ => {
                            let _: serde::de::IgnoredAny = map.next_value()?;
                            continue;
                        }
                    };
                    if seen[slot] {
                        return Err(serde::de::Error::duplicate_field(match slot {
                            0 => "direct_input",
                            1 => "cooperative_cancel",
                            2 => "context_usage",
                            3 => "model_selection",
                            4 => "compaction",
                            _ => "file_root",
                        }));
                    }
                    seen[slot] = true;
                    *flag = map.next_value()?;
                }
                Ok(value)
            }
        }

        deserializer.deserialize_map(CapabilitiesVisitor)
    }
}

/// The two resident capabilities granted by a launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResidentCapabilities {
    pub coordinator: bool,
    pub can_spawn: bool,
}

/// The activity map, which is the session list itself.
///
/// `models` is required, and the whole map is refused if any row is
/// unreadable. Half a session list is worse than none: the operator cannot
/// reach the stop control of a resident missing from the map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    pub models: Vec<ModelRow>,
    /// Current capacity warnings, repeated on every map until the condition
    /// clears.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<DiskWarning>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskWarningLevel {
    Warning,
    Emergency,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskWarning {
    pub kind: DiskWarningKind,
    pub path: String,
    pub available_bytes: u64,
    pub total_bytes: u64,
    pub level: DiskWarningLevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskWarningKind {
    Disk,
}

impl ServerPayload for Activity {
    const KINDS: &'static [&'static str] = &[MODELS];
}

/// The outcome of a compaction the operator requested.
///
/// The words are separate because the operator acts on each differently.
/// `Busy` means the harness was mid-turn and nothing was attempted, so asking
/// again shortly works. `Unanswered` is this server's word, never a
/// harness's: a resident whose shim predates the deploy that introduced the
/// instruction drops it without answering, so the server must turn the
/// missing answer into an outcome. Neither is `Failed`, which means the
/// harness tried and could not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactResult {
    Compacted,
    Busy,
    Refused,
    Unsupported,
    Failed,
    Unanswered,
}

/// The answer to a compact, correlated by the nonce the request carried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactAck {
    pub model_id: String,
    pub nonce: String,
    pub result: CompactResult,
    /// The harness's own sentence, if it gave one. Claude answers a refused
    /// compaction with prose ("Not enough messages to compact." was measured
    /// on 2.1.251), which says more than any word this side would substitute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ServerPayload for CompactAck {
    const KINDS: &'static [&'static str] = &[COMPACT_ACK];
}

/// The outcome of a model switch the operator requested.
///
/// Words like [`CompactResult`]'s, separate for the same reason: the operator
/// acts on each differently. `Busy` means the harness was mid-turn and nothing
/// was attempted, so tapping again shortly works. It is not a failure and
/// must not be drawn as one. `Refused` is decided by the control plane, before
/// any harness is asked, for a model this resident does not offer. `Failed`
/// means the harness tried and did not switch. `Unanswered` is this server's
/// word, never a harness's: a shim that predates the deploy carrying the
/// instruction drops it without answering, so the server must turn the
/// missing answer into an outcome.
///
/// `Accepted` rather than a past tense, because on one harness the switch is
/// a parameter of a turn not yet started: the harness accepted the request
/// but is not yet running the model. The running model is reported
/// separately, on [`ModelRow::harness_model`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessModelResult {
    Accepted,
    Busy,
    Refused,
    Unsupported,
    Failed,
    Unanswered,
}

/// The answer to a `set_harness_model`, correlated by the nonce the request
/// carried.
///
/// `model_id` is the *resident*. The requested model is not echoed, because
/// the phone holds the pending request and matches this answer to it by
/// nonce.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessModelAck {
    pub model_id: String,
    pub nonce: String,
    pub result: HarnessModelResult,
    /// The sentence to show, if any, from the side that determined the
    /// reason. On `Failed` it is the harness's own prose, carried for the
    /// reason given on [`CompactAck::detail`]. On `Refused` it is the control
    /// plane's, distinguishing a model missing from this resident's list from
    /// a resident that reported no list. The two need different sentences,
    /// because restarting the session resolves the second and not the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ServerPayload for HarnessModelAck {
    const KINDS: &'static [&'static str] = &[HARNESS_MODEL_ACK];
}

/// Where an offered model runs: on this computer, or in Ollama's cloud.
///
/// A closed set, because the phone draws each as its own tag and could not
/// show a word it has no tag for. Only the Ollama row sets one. The other
/// harnesses' models carry none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelPlace {
    Local,
    Cloud,
}

/// One model a launch can start on.
///
/// `id` is the canonical run name: what a launch carries, what the recent
/// list stores, and what the offer is checked against. `label` is what the
/// wheel shows, and differs from `id` only where the catalogue's own name is
/// shorter than the run name (an Ollama cloud model).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchModelEntry {
    pub id: String,
    pub label: String,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub place: Option<ModelPlace>,
}

/// The models one harness row offers at launch, answering a `launch_models`
/// and correlated by its nonce. Sent to the asking device alone and never
/// stored.
///
/// `recent` lists ids from `models`, newest first. `default` is the id the
/// wheel shows first when no model has been used yet: the harness's own
/// default, which only the server can read (from a Codex configuration, for
/// example), so it is sent rather than guessed on the phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchModelsAnswer {
    pub nonce: String,
    pub models: Vec<LaunchModelEntry>,
    pub recent: Vec<String>,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub default: Option<String>,
    /// The source of the list did not answer. `models` is then empty, which
    /// differs from a source that offers nothing.
    pub unreachable: bool,
}

impl ServerPayload for LaunchModelsAnswer {
    const KINDS: &'static [&'static str] = &[LAUNCH_MODELS_ANSWER];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("nonce", &self.nonce)
    }
}

/// Why the control plane refused a well-formed launch, carried as
/// [`LaunchAck::reason`] on a `refused` ack.
///
/// Not a [`crate::link::RefusedCommand`] or [`crate::link::RefusalReason`]:
/// those describe the boundary refusing a malformed or replayed command, and
/// this launch parsed correctly and was refused for what it requested. The
/// phone has a sentence for each word, and the conformance vectors generate
/// an exemplar per word so the two stay in step. Most launch refusals carry a
/// sentence the server wrote. This set holds only the words that have no
/// server sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchRefusal {
    /// The model the launch named is not in that row's current offer.
    ModelNotOffered,
}

impl LaunchRefusal {
    /// Every word, for the conformance generator to iterate over.
    pub const ALL: [LaunchRefusal; 1] = [LaunchRefusal::ModelNotOffered];

    /// The word on the wire. Spelled out, as in `RefusedCommand::as_wire`, so
    /// renaming a variant cannot change a word the phone matches on.
    pub fn as_wire(&self) -> &'static str {
        match self {
            LaunchRefusal::ModelNotOffered => "model_not_offered",
        }
    }
}

/// `model_id` may be absent, unlike the correlation tokens on the acks. The
/// frame's envelope also names the session, so this copy is a convenience
/// rather than the key the record is filed under, and the module's rule
/// (required only where absence makes the frame unusable) does not require
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResidentExited {
    #[serde(default)]
    pub model_id: String,
    /// The harness's exit code, or `null` where the exit was observed as the
    /// connection closing with no code reported. Written as an explicit null
    /// in that case, so this is a plain `Option`.
    #[serde(default)]
    pub code: Option<i32>,
}

impl ServerPayload for ResidentExited {
    const KINDS: &'static [&'static str] = &[RESIDENT_EXITED];
}

/// The answer to an `approval_response`.
///
/// The only ack that names more than its nonce: a phone can hold several
/// cards for one session at once, so the ack names the approval request as
/// well as the nonce, and both are required for the same reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalAck {
    #[serde(default)]
    pub model_id: String,
    pub request_id: String,
    pub nonce: String,
    /// `resolved`, `stale`, `undelivered`, `busy` or `invalid`. Open for the
    /// reason [`CommandAck::result`] is: a word a device does not recognise
    /// still clears the pending approval.
    #[serde(default)]
    pub result: String,
}

impl ServerPayload for ApprovalAck {
    const KINDS: &'static [&'static str] = &[APPROVAL_ACK];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("nonce", &self.nonce)?;
        non_empty("request_id", &self.request_id)
    }
}

/// The sessions one device asked to be notified about.
///
/// Built per device by the tunnel rather than read from a channel log, so the
/// frame carrying it has no sequence. The ids are sorted, so an identical
/// answer compares equal and the device does not redraw while the operator is
/// touching the list. An absent list means the device has no notifications
/// turned on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotifyState {
    #[serde(default)]
    pub models: Vec<String>,
}

impl ServerPayload for NotifyState {
    const KINDS: &'static [&'static str] = &[NOTIFY_STATE];
}

/// A refused command that had no session to be recorded against, so it is
/// sent on `control` instead of a trace.
///
/// Two machine words and nothing else, which is the security property: no
/// bytes of the refused frame are carried. A parser's error names the
/// offending field, and for an unknown field in a signed payload that name
/// *is* the sender's text, so the operator is shown only a word from a closed
/// set this server defines. [`Refused::new`] builds one, and the fields are
/// public so a reader can hold one.
///
/// **Both words are required**, unlike almost everything else here: a
/// refusal that cannot say which command or why is a line on the operator's
/// list naming nothing, and the record exists to inform the operator.
///
/// **The words themselves are open strings**, for the reason
/// [`ModelRow::state`] is: a word this reader does not recognise comes from a
/// newer server, and refusing the whole record over it would hide the refusal
/// the record exists to report. The phone, which holds the sentences, decides
/// which words have one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    /// The refused command, as [`crate::link::RefusedCommand`]'s wire word.
    pub command: String,
    /// The reason, as [`crate::link::RefusalReason`]'s wire word: the class
    /// of malformation, never the field that carried it.
    pub because: String,
    /// The refused command's nonce, when the refusal read one from a
    /// verified, parsed payload and it is short lowercase hex (see
    /// [`crate::link::carried_nonce`]). The device that sent the command uses
    /// it to tell its refusal from another device's, because a refusal on
    /// `control` names no session. Absent otherwise, and on every record
    /// written before the field existed.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub nonce: Option<String>,
}

impl Refused {
    /// Builds a refusal from the two closed sets that carry it over the
    /// internal link.
    ///
    /// The words come from each enum's `as_wire`, not from a `serde` derive
    /// over its variant names: they are read back from a durable trace months
    /// later and must not change when a variant is renamed.
    pub fn new(command: crate::link::RefusedCommand, because: crate::link::RefusalReason) -> Self {
        Self {
            command: command.as_wire().to_string(),
            because: because.as_wire().to_string(),
            nonce: None,
        }
    }

    pub fn carrying(self, nonce: Option<&str>) -> Self {
        Self {
            nonce: nonce.and_then(crate::link::carried_nonce),
            ..self
        }
    }
}

impl ServerPayload for Refused {
    const KINDS: &'static [&'static str] = &[REFUSED];
}

/// One name in a directory inside a resident's working directory.
///
/// All four fields are required, for the reason [`Entry`]'s three are: an
/// entry with a missing field renders a row claiming a file has an undefined
/// number of bytes, so a listing with one bad row is refused whole.
///
/// `kind` is an open string (`dir` or `file`), not a closed set, for the
/// reason [`ModelRow::state`] is. A word this reader does not recognise comes
/// from a newer server, and hiding a directory from the operator is worse than
/// showing a row with the wrong icon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub kind: String,
    /// Bytes for a file. For a directory it is the size the filesystem
    /// reports, which is not the size of its contents.
    pub size: u64,
    /// Modification time in ms since the epoch, or 0 when stat fails.
    pub modified: u64,
}

/// One directory inside a resident's working directory, as the phone reads
/// it, and, on the same kind, the answer to a failed read.
///
/// Distinct from [`Listing`], which answers the launch picker: that one counts
/// residents per directory and lists directories only, because its purpose is
/// choosing where to start work. This one lists every name.
///
/// `path` is **relative to the session root**, and `""` is the root itself.
/// An absolute path would send the phone the location of a directory it may
/// not reach, and containment is decided on the server, not in the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListing {
    #[serde(default)]
    pub model_id: String,
    /// Present for a native conversation's file request. Records the measured
    /// execution scope and the owner whose verified root was used or refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeFileMetadata>,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub entries: Vec<FileEntry>,
    /// How many entries were left out because the listing was capped.
    /// Omitted when none were. A count rather than a flag, because for a
    /// directory showing 500 of its names the operator needs to know how many
    /// are not shown. Omitted rather than sent as zero, so readers need no
    /// special case for the ordinary listing.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub truncated: Option<u64>,
    /// Why the read failed, if it did. A failure carries no entries, so
    /// `entries` is not required.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub error: Option<String>,
    /// The read this answers. A device that sent no nonce receives none, for
    /// the reason given on [`Listing::nonce`].
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub nonce: Option<String>,
}

impl ServerPayload for FileListing {
    const KINDS: &'static [&'static str] = &[FILE_LISTING];
}

/// A window of one file's text, with enough about the whole file for the
/// scroll rail to position it.
///
/// The window is a **byte range widened to character boundaries**, never a
/// range of lines: a single minified line of several megabytes is common in a
/// resident's directory, and a window that had to start and end on line
/// boundaries could not advance past such a line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileWindow {
    #[serde(default)]
    pub model_id: String,
    /// Present for a native conversation's file request. Records the measured
    /// execution scope and the owner whose verified root was used or refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeFileMetadata>,
    /// Relative to the session root, as [`FileListing::path`] is.
    #[serde(default)]
    pub path: String,
    /// The whole file's size, so the rail can size itself without a second
    /// request.
    ///
    /// Required, for the reason given on [`Heartbeat::t`]: absent fields are
    /// accepted only for a server that predates them, and no server predates
    /// this type. A default here costs more than a refusal, as
    /// [`FileWindow::offset`] explains.
    pub total: u64,
    /// The window's start in the file.
    ///
    /// **Required, because a default here would cause a defect.** Zero is a
    /// valid value, the top of the file, so an absent `offset` read through a
    /// default cannot be distinguished from a window that starts at the
    /// beginning. A reader would draw the middle of a file as its opening
    /// lines and place the rail at the top, with no error. That is the shape
    /// of the three defects the typed boundary was built to prevent: a field
    /// absent, defaulted, and acted on with no visible failure.
    pub offset: u64,
    /// How many bytes of the file this window covers. Not the length of `text`
    /// in characters, and not its length after JSON escaping.
    ///
    /// Required for the reason given on [`FileWindow::offset`]: the reader
    /// adds it to the offset to request the next window, so a defaulted zero
    /// would not read as a short window but as a rail that cannot advance.
    pub length: u64,
    /// The 1-based line number of the window's first line, if the server
    /// counted lines. Absent above the line-count ceiling, where the reader
    /// shows a percentage instead. Absent rather than zero, because a 1-based
    /// number has no value meaning unknown.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub first_line: Option<u64>,
    #[serde(default)]
    pub text: String,
    /// `not_text`, `unreadable` or `too_large`, set **instead of** `text`. A
    /// machine word the app turns into a sentence, for the reason
    /// [`Refused::because`] is one: the phone, which holds the sentences,
    /// decides which words have one, so an unknown word is still shown as a
    /// refusal rather than as an unreadable body.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub refused: Option<String>,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub nonce: Option<String>,
}

impl ServerPayload for FileWindow {
    const KINDS: &'static [&'static str] = &[FILE_WINDOW];
}

/// The words a [`FoundTranscript`] may be refused with. A closed list on this
/// side so a vector exemplar is generated for each, and the app's sentence
/// table is checked against it in both directions.
pub const FOUND_TRANSCRIPT_REFUSALS: &[&str] = &[
    "no_session_id",
    "no_transcript_yet",
    "gone",
    "not_saved",
    "unreadable",
    "busy",
];

/// One page of a found Claude Code conversation, read-only, sent only to the
/// device that asked and never stored.
///
/// `from` and `end` are byte offsets into the transcript, both at line starts:
/// the first line served and the line after the last. The app requests older
/// lines `before` a `from` and newer ones `after` an `end`. `size` is the file
/// size the server read. All three are required for the reason given on
/// [`FileWindow::offset`]: zero is a real position, so a defaulted one would
/// draw a page in the wrong place with no visible failure.
///
/// Unknown fields are accepted, as on every body here: no server body is
/// signed, and accepting them lets the protocol grow without a version bump.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundTranscript {
    /// The found row's id, `found/<owner>/<pid>-<starttime>`.
    pub model_id: String,
    /// Records in the live trace's shape, oldest first. Empty when refused.
    /// Each is `{"type", "message", "timestamp", "typed"}`: `typed` is true
    /// only on a `user` record a person typed, as opposed to text the harness
    /// or a driving program added, so the app draws only those as prompts and
    /// collapses the rest as context.
    pub records: Vec<serde_json::Value>,
    pub from: u64,
    pub end: u64,
    pub size: u64,
    /// How many lines were skipped because a single line would not fit in a
    /// frame. Omitted when none were.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub too_large: Option<u64>,
    /// One of [`FOUND_TRANSCRIPT_REFUSALS`], set instead of records. An open
    /// string when read, for the reason given on [`FileWindow::refused`].
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub refused: Option<String>,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub nonce: Option<String>,
}

impl ServerPayload for FoundTranscript {
    const KINDS: &'static [&'static str] = &[FOUND_TRANSCRIPT];
}

/// A minted preview capability: the app frames `preview/<token>`, and the
/// server redeems the token for every request that arrives before it expires.
/// A reload is a second GET, and a PDF viewer reads a document by byte range,
/// so one document takes many requests.
///
/// `token` is required and checked non-empty. It is the only field here that
/// is a capability rather than a description: an empty token redeems nothing,
/// and a body without one leaves the app unable to build the URL. `kind` is
/// required too and is a closed set of one, `pdf`: the app passes the token to
/// the browser engine's PDF viewer, so a body naming another kind describes a
/// document nothing serves, and both this type and the app's parser refuse it.
///
/// The token is **not bound to a device and cannot be**: a plain GET carries
/// nothing that identifies a device. Possession within the expiry window is
/// the only protection on that route. The body therefore carries no expiry:
/// the server enforces it, and a reader that computed its own could disagree
/// with the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewReady {
    #[serde(default)]
    pub model_id: String,
    /// Present when a native conversation's file was previewed from its
    /// verified execution-owner root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeFileMetadata>,
    pub token: String,
    pub kind: String,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub nonce: Option<String>,
}

/// A preview failed before minting a capability. The nonce identifies the
/// requesting connection and the pending file on that phone. Unknown reason
/// words remain readable so a newer server can use the client's fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewRefused {
    pub nonce: String,
    pub reason: String,
}

impl ServerPayload for PreviewRefused {
    const KINDS: &'static [&'static str] = &[PREVIEW_REFUSED];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("nonce", &self.nonce)
    }
}

/// The one kind a preview is served as.
pub const PREVIEW_KIND_PDF: &str = "pdf";

/// Typed provenance attached to a native file response. The reported child
/// cwd is deliberately absent: it is display metadata, never authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeFileMetadata {
    pub execution_owner_id: String,
    pub scope: NativeExecutionScope,
}

/// Delegation records kept on the parent. The original envelope is kept for
/// inspection, and only immediate children with a confirmed binding become
/// route links.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeDelegationTrace {
    pub item_id: String,
    pub thread_ids: Vec<String>,
    pub child_ids: Vec<String>,
    pub raw: serde_json::Value,
}

impl ServerPayload for PreviewReady {
    const KINDS: &'static [&'static str] = &[PREVIEW_READY];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("token", &self.token)?;
        if self.kind != PREVIEW_KIND_PDF {
            return Err(PayloadError::Invalid {
                field: "kind",
                want: "pdf, the only kind a preview is served as",
            });
        }
        Ok(())
    }
}

/// One enrolment on the answer to a `list_devices`.
///
/// The server sets every field, and the phone cannot derive any of them:
/// each states what *this* server can do (which device the connection belongs
/// to, whether a tunnel address is recorded, what to type at the desk
/// instead), so a reader that recomputed one could contradict the server.
///
/// **Every field except `note` is required**, which is stricter than this
/// module's rule suggests, for the reason [`Entry`] and [`FileEntry`] give: a
/// row with a missing field draws a nameless line, or a revoke control set by
/// a default. Either default for `revocable` costs the operator: `true` offers
/// a slider that cannot work, and `false` hides one that would. `this_one`
/// decides whether the row is the phone in the operator's hand. The client's
/// reader drops a row it cannot read and shows the rest of the listing, while
/// this side refuses the body, and the vectors record that difference rather
/// than hide it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRow {
    pub device_id: String,
    pub name: String,
    /// The leading characters of the device's signing key, which the operator
    /// reads off the phone and types at the desk. Always compared whole, never
    /// by prefix.
    pub fingerprint: String,
    pub enrolled_at: u64,
    /// True for the phone in the operator's hand, decided from the Noise
    /// session and never from anything a device sent.
    pub this_one: bool,
    /// Whether a tap on this row can remove the device's access *completely*,
    /// which requires a tunnel address on the record, because full removal
    /// includes the WireGuard peer.
    pub revocable: bool,
    /// What to do instead, for a row a phone cannot revoke.
    ///
    /// Written as an explicit null when there is nothing to say, so every row
    /// has the same shape, hence a plain `Option` rather than a skipped one.
    /// Also accepted absent, which is what a server older than the field
    /// sends.
    #[serde(default)]
    pub note: Option<String>,
    /// When this device last connected, in Unix milliseconds. Zero means
    /// unknown. Defaulted, so a server older than the field reads as unknown.
    #[serde(default)]
    pub last_seen_at: u64,
}

/// Every phone enrolled on this server, as the asking phone reads it.
///
/// `devices` is required, and the body is refused whole if any row is
/// unreadable, for the reason given on [`Activity`]: a partial listing hides a
/// device's revoke control, and the operator cannot tell a hidden device from
/// one already removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceList {
    pub devices: Vec<DeviceRow>,
}

impl ServerPayload for DeviceList {
    const KINDS: &'static [&'static str] = &[DEVICE_LIST];
}

/// The outcome of a `revoke_device`.
///
/// **Always sent, whatever the outcome, and always with the nonce the device
/// signed.** The phone shows a spinner on one row until an answer with that
/// nonce arrives. An outcome sent as no frame, or without the nonce, would
/// leave that sheet waiting indefinitely. So `nonce` is required and checked
/// non-empty, and so is `device_id`, the row the answer concerns.
///
/// `ok` is required and has no default. It is the answer that says whether a
/// device still has access to this server, and a body whose outcome cannot be
/// read must resolve nothing rather than guess: a default of `true` would
/// show a removal that did not happen, and a default of `false` would send
/// the operator to the desk over a device already removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeAck {
    pub nonce: String,
    pub device_id: String,
    /// True only when every step of the revoke ran.
    pub ok: bool,
    /// Why the revoke did not complete: this server's own closed word, or the
    /// root helper's word carried verbatim.
    ///
    /// An **open string**, for the reason given on [`Refused::because`]. The
    /// helper's refusals concern the tunnel and this server's concern itself,
    /// so the two vocabularies are kept separate, and a word the phone has no
    /// sentence for still reaches the operator as the only description of the
    /// refusal.
    ///
    /// Written as an explicit null on success, so this is a plain `Option`.
    #[serde(default)]
    pub reason: Option<String>,
}

impl ServerPayload for RevokeAck {
    const KINDS: &'static [&'static str] = &[REVOKE_ACK];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("nonce", &self.nonce)?;
        non_empty("device_id", &self.device_id)
    }
}

/// One usage window as a harness reported it: how much is used, and when it
/// resets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    /// The share used, in whole percent, rounded to the nearest whole number
    /// and never below zero. Not capped at 100: a harness reporting more than
    /// the whole window has reported something the phone should be able to
    /// show.
    pub pct: u32,
    /// When the window resets, in Unix milliseconds.
    pub resets_at_ms: i64,
}

/// What one harness answered about its usage limits.
///
/// **A window is absent rather than zero when it was not reported.** Zero
/// states that the window is unused, and an unreported window is a different
/// fact, which the phone draws as a dash. When set, `error` is the sentence
/// the operator reads explaining why there is no number, and a body carrying
/// one carries no window from an earlier check: a stale number shown as
/// current is the failure this shape exists to prevent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<Window>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<Window>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When this harness was asked, in Unix milliseconds.
    pub checked_at_ms: i64,
}

/// The answer to a `usage_limits`: one entry per harness, always both.
///
/// Sent only to the asking device and never stored, as `read` answers are,
/// because it is an account's state at one moment rather than an event in a
/// resident's trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageLimits {
    #[serde(rename = "claude-code")]
    pub claude_code: HarnessLimits,
    pub codex: HarnessLimits,
}

impl ServerPayload for UsageLimits {
    const KINDS: &'static [&'static str] = &[USAGE_LIMITS];
}

/// The phone leaving an app screen: Back cancels that screen's pending open
/// and stops its running app.
///
/// A device-to-server body, and **unsigned**: it can only stop what the same
/// device's signed `open_app` started, and the session authenticates it, as
/// with `notify`. `screen` is the value the phone's `open_app` named, so a
/// late close of an older screen cannot stop a newer one opened since.
/// Unknown fields are accepted, as on every unsigned body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseApp {
    pub model_id: String,
    pub path: String,
    pub screen: String,
}

impl CloseApp {
    /// Reads a body the device sent. Refuses an empty `model_id` or `screen`,
    /// because each names the target.
    pub fn from_body(body: &serde_json::Value) -> Result<Self, PayloadError> {
        let parsed = Self::deserialize(body).map_err(|source| PayloadError::Malformed {
            expected: &[CLOSE_APP],
            source,
        })?;
        non_empty("model_id", &parsed.model_id)?;
        non_empty("screen", &parsed.screen)?;
        Ok(parsed)
    }
}

/// A device naming itself. **Unsigned**, and the device is taken from the
/// session, never from this body, as with `notify`. The registry trims and
/// bounds the name, and this type only parses it. Unknown fields are accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameDevice {
    pub name: String,
}

impl RenameDevice {
    pub fn from_body(body: &serde_json::Value) -> Result<Self, PayloadError> {
        Self::deserialize(body).map_err(|source| PayloadError::Malformed {
            expected: &[RENAME_DEVICE],
            source,
        })
    }
}

/// Why a rename was refused. A closed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenameRefusal {
    Blank,
    TooLong,
}

impl RenameRefusal {
    /// Every word, pinned by a match with no catch-all arm in
    /// `proto/tests/payload.rs`.
    pub const ALL: [RenameRefusal; 2] = [RenameRefusal::Blank, RenameRefusal::TooLong];

    pub fn as_wire(&self) -> &'static str {
        match self {
            RenameRefusal::Blank => "blank",
            RenameRefusal::TooLong => "too_long",
        }
    }
}

/// The answer to a refused `rename_device`, sent to the asking device alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameRefused {
    pub reason: RenameRefusal,
}

impl ServerPayload for RenameRefused {
    const KINDS: &'static [&'static str] = &[RENAME_REFUSED];
}

/// An app is open, and the phone may frame `origin`.
///
/// `started` is true when this open started the process, so the frame must
/// load afresh, and false when the process was already running. `nonce`
/// echoes the `open_app` this answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppReady {
    pub model_id: String,
    pub path: String,
    /// The name the app's manifest gives it.
    pub name: String,
    pub origin: String,
    pub started: bool,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub manifest: Option<bool>,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub nonce: Option<String>,
}

impl ServerPayload for AppReady {
    const KINDS: &'static [&'static str] = &[APP_READY];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("origin", &self.origin)
    }
}

/// An app did not open, and why.
///
/// `detail` is present for `bad-manifest`, where it names the field, and for
/// `start-failed` when the sandbox on the server cannot be used, where it is
/// the sentence the phone shows. Any other refusal carries none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRefused {
    pub model_id: String,
    pub path: String,
    pub reason: crate::app::AppRefusal,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub detail: Option<String>,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub nonce: Option<String>,
}

impl ServerPayload for AppRefused {
    const KINDS: &'static [&'static str] = &[APP_REFUSED];
}

/// The `sha256` of a `changed` answer whose file on disk is larger than
/// [`crate::write::EDIT_MAX_BYTES`]. Such a file cannot match any text an
/// editor sent, so it is not read whole under the write lock to be hashed.
/// No text of at most that size has this hash, so a reader comparing it with
/// a draft's hash never finds them equal.
pub const TOO_LARGE_TO_EDIT_SHA256: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// What became of one part of a save. See [`FileWrite`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteOutcome {
    /// A part before the last was held, waiting for the rest of the upload.
    Received,
    /// The whole text was written. `sha256` is the new file's hash.
    Saved,
    /// The file on disk no longer has the hash the device loaded, so nothing
    /// was written. `sha256` is the hash of what is on disk now, or
    /// [`TOO_LARGE_TO_EDIT_SHA256`] when the file has grown past
    /// [`crate::write::EDIT_MAX_BYTES`] and was not hashed.
    Changed,
    /// Nothing was written, for the `reason` given.
    Refused,
}

/// Why a part of a save was refused. Machine words: the phone has its own
/// sentence for each, and the conformance vectors mint one exemplar per word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteRefusal {
    /// The text is larger than [`crate::write::EDIT_MAX_BYTES`].
    TooLarge,
    /// The path names no regular file: absent, a directory, or anything else.
    NotAFile,
    /// The path leaves the resident's working directory.
    Outside,
    /// The file or the session's directory could not be read or written.
    Unreadable,
    /// The part does not continue the upload this server holds for the
    /// device: out of order, from an upload a newer one replaced, or after a
    /// restart lost the earlier parts. Nothing of that upload is written.
    Incomplete,
    /// No worker was free to write. Nothing was written, and the save may be
    /// sent again.
    Busy,
    /// The file's permissions do not let the operator's account write it. A
    /// rename needs only the directory's permission, so without this check a
    /// read-only file would be replaced.
    ReadOnly,
}

impl WriteRefusal {
    /// Every word, for the conformance generator to iterate over.
    pub const ALL: [WriteRefusal; 7] = [
        WriteRefusal::TooLarge,
        WriteRefusal::NotAFile,
        WriteRefusal::Outside,
        WriteRefusal::Unreadable,
        WriteRefusal::Incomplete,
        WriteRefusal::Busy,
        WriteRefusal::ReadOnly,
    ];
}

/// The answer to one part of a `write_file`, correlated by that part's nonce.
///
/// Sent as a direct answer to the asking device alone and never stored: the
/// control log is broadcast to every device and kept, and what a save did to
/// one file belongs to the device that saved it. `sha256` is present on
/// `saved` and `changed`, `reason` on `refused`, and both are absent
/// otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileWrite {
    pub model_id: String,
    pub path: String,
    pub upload_id: String,
    pub part: u32,
    pub outcome: WriteOutcome,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub sha256: Option<String>,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub reason: Option<WriteRefusal>,
    pub nonce: String,
}

impl ServerPayload for FileWrite {
    const KINDS: &'static [&'static str] = &[FILE_WRITE];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("nonce", &self.nonce)?;
        let hashed = matches!(self.outcome, WriteOutcome::Saved | WriteOutcome::Changed);
        if hashed != self.sha256.is_some() {
            return Err(PayloadError::Invalid {
                field: "sha256",
                want: "present exactly on a saved or changed outcome",
            });
        }
        if let Some(sha) = &self.sha256 {
            if sha.len() != 64 || !sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err(PayloadError::Invalid {
                    field: "sha256",
                    want: "64 lower-case hex characters",
                });
            }
        }
        if (self.outcome == WriteOutcome::Refused) != self.reason.is_some() {
            return Err(PayloadError::Invalid {
                field: "reason",
                want: "present exactly on a refused outcome",
            });
        }
        Ok(())
    }
}

/// A command the control plane could not carry out and had no answer of the
/// command's own kind for: the worker pool was full, the body could not be
/// read, or no handler exists for the kind. The device ends the request that
/// holds `nonce` with the outcome that request's deadline would produce,
/// immediately rather than after the deadline.
///
/// No reason is sent. Nothing on the phone would read one, since the outcome
/// shown is the deadline's, and the server's log records the reason.
/// `command` is the refused frame kind, for that log and for a reader of the
/// wire. The phone matches by `nonce` alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestRefused {
    pub command: String,
    pub nonce: String,
}

impl ServerPayload for RequestRefused {
    const KINDS: &'static [&'static str] = &[REQUEST_REFUSED];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("nonce", &self.nonce)
    }
}

/// The most candidates one [`ResolvePaths`] may carry.
///
/// This constant and the two byte bounds after it are derived from the frame
/// limit, not round numbers below it. The widest request they admit and the
/// widest answer to it each serialize to one frame of at most
/// [`crate::frame::MAX_FRAME_BYTES`], with the direct envelope's resident id
/// absent, counters at their widest, and every string at its worst JSON
/// escaping. One more unit of any of the three would not fit.
/// `proto/tests/payload.rs` measures both frames, so changing one number
/// means deriving the others again.
pub const MAX_RESOLVE_CANDIDATES: usize = 32;

/// The longest one candidate may be, in bytes.
///
/// Narrower than [`MAX_RESOLVED_PATH_BYTES`] because a candidate is arbitrary
/// harness output that may contain control characters, which JSON writes as
/// six bytes each, while a resolved path's widest character is two bytes.
pub const MAX_RESOLVE_CANDIDATE_BYTES: usize = 289;

/// The longest root-relative path an answer may carry, in bytes. A file whose
/// path is longer, or contains a control character, is answered `null`: the
/// device is told it is not a link and is never sent part of a path.
pub const MAX_RESOLVED_PATH_BYTES: usize = 875;

/// The widest correlation nonce a device may put on a request whose answer
/// echoes it. This is the only definition of that width.
///
/// Each answer that echoes a nonce was measured to fit a frame with the nonce
/// at this width, so every bound on such a nonce uses this constant.
/// `tunneld` refuses a wider nonce at the boundary on `read`,
/// `found_transcript`, `resolve_paths` and `finished_children`. `tunel-cp`'s
/// reader measures a window with its stamped fields at this width.
/// [`ResolvePaths`], [`ResolvePathsAnswer`] and the `finished_children` pair
/// check it here. A [`ResolvePaths`] also limits its resident id to this
/// width, because the answer is measured with the id at the same width.
pub const MAX_NONCE_BYTES: usize = 128;

/// A device asking which of `candidates` name exactly one file under a
/// resident's file root.
///
/// **Unsigned**, like `read`: it changes nothing, and its answer goes only to
/// the device the session names. Unknown fields are accepted, as on every
/// unsigned body. A candidate is not interpreted here: it may be empty,
/// include a line suffix or not be a path at all, and each of those is
/// answered `null`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvePaths {
    pub model_id: String,
    pub nonce: String,
    pub candidates: Vec<String>,
}

impl ResolvePaths {
    pub fn from_body(body: &serde_json::Value) -> Result<Self, PayloadError> {
        let parsed = Self::deserialize(body).map_err(|source| PayloadError::Malformed {
            expected: &[RESOLVE_PATHS],
            source,
        })?;
        parsed.check()?;
        Ok(parsed)
    }

    /// The bounds that keep this request, and its answer, within one frame
    /// each.
    pub fn check(&self) -> Result<(), PayloadError> {
        non_empty("model_id", &self.model_id)?;
        non_empty("nonce", &self.nonce)?;
        if self.model_id.len() > MAX_NONCE_BYTES {
            return Err(PayloadError::Invalid {
                field: "model_id",
                want: "at most MAX_NONCE_BYTES bytes",
            });
        }
        if self.nonce.len() > MAX_NONCE_BYTES {
            return Err(PayloadError::Invalid {
                field: "nonce",
                want: "at most MAX_NONCE_BYTES bytes",
            });
        }
        if self.candidates.len() > MAX_RESOLVE_CANDIDATES {
            return Err(PayloadError::Invalid {
                field: "candidates",
                want: "at most MAX_RESOLVE_CANDIDATES entries",
            });
        }
        if self
            .candidates
            .iter()
            .any(|c| c.len() > MAX_RESOLVE_CANDIDATE_BYTES)
        {
            return Err(PayloadError::Invalid {
                field: "candidates",
                want: "entries of at most MAX_RESOLVE_CANDIDATE_BYTES bytes",
            });
        }
        Ok(())
    }
}

/// One candidate that named a file: where it is, relative to the resident's
/// file root. The same form a `read` takes as its `path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPath {
    pub path: String,
}

impl ResolvedPath {
    /// The writer answers `null` for anything else.
    pub fn is_carriable(path: &str) -> bool {
        !path.is_empty()
            && path.len() <= MAX_RESOLVED_PATH_BYTES
            && !path.starts_with('/')
            && !path.split('/').any(|segment| segment == "..")
            && !path.chars().any(char::is_control)
    }
}

/// The answer to a [`ResolvePaths`], correlated by its nonce. Sent to the
/// asking device alone and never stored.
///
/// Exactly one of two forms. `busy` means no worker checked the candidates,
/// so it says nothing about any of them. Otherwise `results` holds one entry
/// per candidate in request order: a path, or `null` for a candidate that is
/// not a link. The two forms are distinct on the wire because an empty or
/// all-null list read in place of `busy` would report a disk check that never
/// ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvePathsAnswer {
    pub nonce: String,
    #[serde(default, skip_serializing_if = "is_not_set")]
    pub busy: bool,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub results: Option<Vec<Option<ResolvedPath>>>,
}

impl ResolvePathsAnswer {
    /// The server had no worker free to check the disk.
    pub fn busy(nonce: String) -> Self {
        Self {
            nonce,
            busy: true,
            results: None,
        }
    }

    /// One result per candidate, in the order the request listed them.
    pub fn results(nonce: String, results: Vec<Option<ResolvedPath>>) -> Self {
        Self {
            nonce,
            busy: false,
            results: Some(results),
        }
    }
}

impl ServerPayload for ResolvePathsAnswer {
    const KINDS: &'static [&'static str] = &[RESOLVE_PATHS_ANSWER];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("nonce", &self.nonce)?;
        if self.nonce.len() > MAX_NONCE_BYTES {
            return Err(PayloadError::Invalid {
                field: "nonce",
                want: "at most MAX_NONCE_BYTES bytes",
            });
        }
        let results = match (&self.results, self.busy) {
            (Some(results), false) => results,
            (None, true) => return Ok(()),
            _ => {
                return Err(PayloadError::Invalid {
                    field: "results",
                    want: "present exactly when busy is not set",
                })
            }
        };
        if results.len() > MAX_RESOLVE_CANDIDATES {
            return Err(PayloadError::Invalid {
                field: "results",
                want: "at most MAX_RESOLVE_CANDIDATES entries",
            });
        }
        if results
            .iter()
            .flatten()
            .any(|found| !ResolvedPath::is_carriable(&found.path))
        {
            return Err(PayloadError::Invalid {
                field: "results",
                want: "relative paths of at most MAX_RESOLVED_PATH_BYTES bytes with no control \
                       character",
            });
        }
        Ok(())
    }
}

/// Bounds for the unsigned `finished_children` read. At the widest JSON
/// escaping, a request in the ids form still serializes as one complete
/// inbound frame.
pub const MAX_FINISHED_CHILD_IDS: usize = 64;
pub const MAX_FINISHED_CHILD_ID_BYTES: usize = 128;
pub const MAX_FINISHED_CHILD_NONCE_BYTES: usize = MAX_NONCE_BYTES;
pub const MAX_FINISHED_CHILD_CURSOR_BYTES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishedChildrenRequest {
    List {
        model_id: String,
        nonce: String,
        after: Option<String>,
    },
    Ids {
        nonce: String,
        ids: Vec<String>,
    },
}

#[derive(Deserialize)]
struct FinishedChildrenListRequest {
    model_id: String,
    nonce: String,
    #[serde(default, deserialize_with = "absent_or_typed")]
    after: Option<String>,
}

#[derive(Deserialize)]
struct FinishedChildrenIdsRequest {
    nonce: String,
    ids: Vec<String>,
}

impl FinishedChildrenRequest {
    /// Reads exactly one request form. Unknown added fields are accepted, but
    /// a body with keys from both forms is refused: otherwise `ids` could be
    /// silently ignored and the body read as a list request.
    pub fn from_body(body: &serde_json::Value) -> Result<Self, PayloadError> {
        let object = body.as_object().ok_or(PayloadError::Invalid {
            field: "body",
            want: "an object",
        })?;
        let has_model = object.contains_key("model_id");
        let has_ids = object.contains_key("ids");
        let has_after = object.contains_key("after");
        let request = match (has_model, has_ids, has_after) {
            (true, false, _) => {
                let parsed = FinishedChildrenListRequest::deserialize(body).map_err(|source| {
                    PayloadError::Malformed {
                        expected: &[FINISHED_CHILDREN],
                        source,
                    }
                })?;
                Self::List {
                    model_id: parsed.model_id,
                    nonce: parsed.nonce,
                    after: parsed.after,
                }
            }
            (false, true, false) => {
                let parsed = FinishedChildrenIdsRequest::deserialize(body).map_err(|source| {
                    PayloadError::Malformed {
                        expected: &[FINISHED_CHILDREN],
                        source,
                    }
                })?;
                Self::Ids {
                    nonce: parsed.nonce,
                    ids: parsed.ids,
                }
            }
            _ => {
                return Err(PayloadError::Invalid {
                    field: "model_id/ids",
                    want: "exactly one request form",
                })
            }
        };
        request.check()?;
        Ok(request)
    }

    pub fn nonce(&self) -> &str {
        match self {
            Self::List { nonce, .. } | Self::Ids { nonce, .. } => nonce,
        }
    }

    fn check(&self) -> Result<(), PayloadError> {
        let (nonce, strings): (&str, Vec<&str>) = match self {
            Self::List {
                model_id,
                nonce,
                after,
            } => {
                non_empty("model_id", model_id)?;
                if model_id.len() > MAX_FINISHED_CHILD_ID_BYTES {
                    return Err(PayloadError::Invalid {
                        field: "model_id",
                        want: "at most MAX_FINISHED_CHILD_ID_BYTES bytes",
                    });
                }
                if after.as_ref().is_some_and(|cursor| {
                    cursor.is_empty()
                        || cursor.len() > MAX_FINISHED_CHILD_CURSOR_BYTES
                        || cursor.split_once(':').is_none_or(|(created_at, id)| {
                            created_at.parse::<u64>().is_err() || id.is_empty()
                        })
                }) {
                    return Err(PayloadError::Invalid {
                        field: "after",
                        want: "a non-empty bounded cursor",
                    });
                }
                (nonce, Vec::new())
            }
            Self::Ids { nonce, ids } => {
                if ids.is_empty() || ids.len() > MAX_FINISHED_CHILD_IDS {
                    return Err(PayloadError::Invalid {
                        field: "ids",
                        want: "between one and MAX_FINISHED_CHILD_IDS entries",
                    });
                }
                (nonce, ids.iter().map(String::as_str).collect())
            }
        };
        non_empty("nonce", nonce)?;
        if nonce.len() > MAX_FINISHED_CHILD_NONCE_BYTES {
            return Err(PayloadError::Invalid {
                field: "nonce",
                want: "at most MAX_FINISHED_CHILD_NONCE_BYTES bytes",
            });
        }
        if strings
            .iter()
            .any(|id| id.is_empty() || id.len() > MAX_FINISHED_CHILD_ID_BYTES)
        {
            return Err(PayloadError::Invalid {
                field: "ids",
                want: "non-empty entries of at most MAX_FINISHED_CHILD_ID_BYTES bytes",
            });
        }
        Ok(())
    }
}

/// A listed activity row. `slim` means only display and free-text strings
/// were shortened, to keep this complete row within one frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishedChildRow {
    #[serde(flatten)]
    pub row: ModelRow,
    #[serde(default, skip_serializing_if = "is_not_set")]
    pub slim: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishedChildEntry {
    pub id: String,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub row: Option<FinishedChildRow>,
    #[serde(default, skip_serializing_if = "is_not_set")]
    pub absent: bool,
    #[serde(default, skip_serializing_if = "is_not_set")]
    pub retry: bool,
}

impl FinishedChildEntry {
    pub fn row(row: FinishedChildRow) -> Self {
        Self {
            id: row.row.id.clone(),
            row: Some(row),
            absent: false,
            retry: false,
        }
    }
    pub fn absent(id: String) -> Self {
        Self {
            id,
            row: None,
            absent: true,
            retry: false,
        }
    }
    pub fn retry(id: String) -> Self {
        Self {
            id,
            row: None,
            absent: false,
            retry: true,
        }
    }
    fn valid(&self) -> bool {
        !self.id.is_empty()
            && usize::from(self.row.is_some()) + usize::from(self.absent) + usize::from(self.retry)
                == 1
            && self.row.as_ref().is_none_or(|row| row.row.id == self.id)
    }
}

/// Direct answer to `finished_children`. Exactly one of `rows` and `entries`
/// is present, and `total` belongs to the paged-list form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishedChildrenAnswer {
    pub nonce: String,
    pub finished_generation: String,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub rows: Option<Vec<FinishedChildRow>>,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub total: Option<u64>,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub next: Option<String>,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub entries: Option<Vec<FinishedChildEntry>>,
}

impl FinishedChildrenAnswer {
    pub fn list(
        nonce: String,
        finished_generation: String,
        rows: Vec<FinishedChildRow>,
        total: u64,
        next: Option<String>,
    ) -> Self {
        Self {
            nonce,
            finished_generation,
            rows: Some(rows),
            total: Some(total),
            next,
            entries: None,
        }
    }

    pub fn ids(
        nonce: String,
        finished_generation: String,
        entries: Vec<FinishedChildEntry>,
    ) -> Self {
        Self {
            nonce,
            finished_generation,
            rows: None,
            total: None,
            next: None,
            entries: Some(entries),
        }
    }
}

impl ServerPayload for FinishedChildrenAnswer {
    const KINDS: &'static [&'static str] = &[FINISHED_CHILDREN_ANSWER];

    fn check(&self) -> Result<(), PayloadError> {
        non_empty("nonce", &self.nonce)?;
        if self.nonce.len() > MAX_FINISHED_CHILD_NONCE_BYTES {
            return Err(PayloadError::Invalid {
                field: "nonce",
                want: "at most MAX_FINISHED_CHILD_NONCE_BYTES bytes",
            });
        }
        match (&self.rows, self.total, &self.entries, &self.next) {
            (Some(_), Some(_), None, next)
                if next.as_ref().is_none_or(|cursor| {
                    !cursor.is_empty()
                        && cursor.len() <= MAX_FINISHED_CHILD_CURSOR_BYTES
                        && cursor.split_once(':').is_some_and(|(created_at, id)| {
                            created_at.parse::<u64>().is_ok() && !id.is_empty()
                        })
                }) => {}
            (None, None, Some(entries), None) if entries.iter().all(FinishedChildEntry::valid) => {}
            _ => {
                return Err(PayloadError::Invalid {
                    field: "rows/total/entries/next",
                    want: "one complete list or ids answer",
                })
            }
        }
        Ok(())
    }
}
