//! The bodies the server sends a device, as one set of types both crates see.
//!
//! The kinds that travel outward are the constants declared below:
//! acknowledgements, a directory listing, the heartbeat, the activity map, a
//! resident's end, the per-device notification echo, a command the server
//! turned away, the three a file explorer inside a conversation is answered
//! with — a listing, a window of one file's text, and a minted preview token —
//! the two that answer a phone asking about the phones enrolled beside it, and
//! the one that answers a phone asking how much of each harness's usage limits
//! the account has used.
//! Each was built with `serde_json::json!` at its construction site and read on
//! the phone by casting, so the only statement of any of their shapes was the
//! pair of places that happened to agree. This module is that statement,
//! written once.
//!
//! ## The envelope is not touched, and these apply above rejoin only
//!
//! [`crate::frame::Frame`] stays an envelope with an untyped body, and
//! deliberately so. The trace store rewrites bodies underneath every kind: a
//! record too large to deliver is replaced by a marker, and a record too large
//! for one frame is cut into pieces carrying `{"chunk": …}` that rejoin
//! regardless of what kind they belong to. A `Frame` that was a discriminated
//! union over these types would make every piece either an invalid instance of
//! its kind or a second "piece" kind threaded through the delivery ring, the
//! per-session high-water mark and the broadcast gate — the machinery whose
//! habit of inferring novelty from a sequence number has already produced
//! three silent-drop defects.
//!
//! So these are read *above* rejoin, and [`ServerPayload::from_frame`] refuses
//! a piece by name rather than failing obscurely inside `serde`. A reader that
//! finds itself holding [`PayloadError::Piece`] is applied at the wrong depth.
//!
//! ## Strictness follows authority, and none of this carries any
//!
//! A signed payload is closed — see [`crate::action`] — because a field the
//! signer wrote and the server ignored changes the meaning of what was signed.
//! Nothing here is signed: these bodies are the server describing itself to a
//! device that has already authenticated the session. So the rule is the read
//! path's rule, in three parts:
//!
//! * **present but wrongly typed is refused.** This is the shape of the live
//!   defects this round exists for: a field of the wrong type read through a
//!   default and acted on, with nothing observably breaking.
//! * **absent is tolerated**, which is what allows a field to be added without
//!   a version bump — and a version bump is a phone that shows nothing until
//!   the operator force-closes it. A field is required here only where its
//!   absence leaves the frame unusable: a correlation token that would match
//!   nothing, or the single field that *is* the payload.
//! * **unknown fields are tolerated**, everywhere, for the same reason.
//!
//! `null` does not follow from those three and is settled field by field. It
//! is refused wherever the server never sends one — a null is a sender this
//! server does not understand, not an older one — and accepted at exactly the
//! three places the server writes one deliberately: a listing's `parent` at
//! the root, a chat ack's `reason` when there is nothing to say, and a
//! resident's exit `code` when its connection closed without reporting one.
//! [`absent_or_typed`] is what makes the difference expressible.
//!
//! ## Writer and reader are not equally strict, and that is not drift
//!
//! These types are the **writer's** statement of the wire. The client's
//! validators (`pwa/src/frame-body.ts`) are the **reader's**, and on two
//! fields the two deliberately disagree. Anything comparing the languages
//! field by field — a conformance-vector generator especially — has to encode
//! this rather than report it:
//!
//! * [`Heartbeat::t`] is **required here** and the client's `parseHeartbeat`
//!   **cannot fail at all**. This server is the writer and has always written
//!   a `t`, so a beat without one is a sender it does not have; the reader
//!   sits on the one path where refusing is catastrophic, because what proves
//!   the kill switch is still there is that the frame arrived and not what it
//!   said. A reader that rejected a beat would take the "kill switch may be
//!   down" warning down with it and nothing would go red.
//! * [`ChatAck::delivered`] is **strictly boolean here** and is **not read at
//!   all** by the client's `parseAck`, which carries only the correlation and
//!   the result.
//!
//! The consequence for conformance vectors: **a must-reject exemplar belongs
//! to a side.** These two have no shared one — a body that must be refused
//! here is one the client is required to accept — so a vector set that
//! assumed one exemplar list for both languages would be asserting a defect
//! into existence.
//!
//! ## Round-tripping is part of the contract
//!
//! Each type serializes to exactly the bytes its construction site builds
//! today, including which keys are omitted and which are written as an
//! explicit null. A type that parsed the wire but re-emitted a different shape
//! would rewrite the protocol the first time a handler was ported onto it, and
//! the tests assert the bytes rather than the fields for that reason.

use crate::frame::Frame;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

/// The frame kinds this module types. Declared once so that a handler being
/// ported cannot invent a spelling, and so a conformance-vector generator has
/// a list to walk rather than one to keep in step by hand.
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
/// The control plane could not carry out a command a device sent and has no
/// answer of that command's own to give. Sent to the asking device alone,
/// correlated by the command's nonce. See [`RequestRefused`].
pub const REQUEST_REFUSED: &str = "request_refused";

/// The longest a device name may be, in characters, after trimming.
pub const DEVICE_NAME_MAX: usize = 32;

/// Why a frame could not be read as the body it claimed to be.
#[derive(Debug, thiserror::Error)]
pub enum PayloadError {
    /// The frame is one piece of a split record. Whole records only: see this
    /// module's note on why these types sit above rejoin.
    #[error("a {expected:?} body cannot be read from piece {part:?} of a split record")]
    Piece {
        expected: &'static [&'static str],
        part: Option<u32>,
    },
    /// The frame carries a different kind's body.
    #[error("a {expected:?} body cannot be read from a {actual:?} frame")]
    WrongKind {
        expected: &'static [&'static str],
        actual: String,
    },
    /// The frame carries no body at all.
    #[error("a {expected:?} frame carried no body")]
    NoBody { expected: &'static [&'static str] },
    /// A field was absent where it is required, or present carrying the wrong
    /// type. `serde`'s own account names the field, which is safe to log here
    /// because these bodies are this server's own construction — unlike a
    /// signed payload, where an unknown field's name is the sender's bytes.
    #[error("{source}")]
    Malformed {
        expected: &'static [&'static str],
        #[source]
        source: serde_json::Error,
    },
    /// A field that exists to be matched against something arrived empty, so
    /// it matches nothing — or everything, depending on how the reader looks
    /// it up. Neither is an answer, and both are worse than a refusal.
    #[error("{field} is present but empty, so it correlates with nothing")]
    Empty { field: &'static str },
    /// A field is present, non-empty and of the right JSON type, but fails a
    /// domain constraint the type itself cannot express — a hash of the wrong
    /// length, say. Distinct from [`PayloadError::Empty`], which is about a
    /// missing value rather than a malshaped one, and distinct from
    /// [`PayloadError::Malformed`], which is `serde`'s own account rather than
    /// a check the payload runs on itself.
    #[error("{field} is present but not {want}")]
    Invalid {
        field: &'static str,
        want: &'static str,
    },
}

/// One server→device body.
///
/// The kind list is on the type rather than passed in, so that reading a body
/// is a statement about which frame it may have come out of. Three kinds share
/// one shape ([`CommandAck`]) and that is the only reason this is a list.
pub trait ServerPayload: Serialize + Sized + for<'de> Deserialize<'de> {
    /// The frame kinds that carry this shape.
    const KINDS: &'static [&'static str];

    /// Field checks `serde` cannot state: emptiness, which is a value rather
    /// than a type. Defaults to nothing to check.
    fn check(&self) -> Result<(), PayloadError> {
        Ok(())
    }

    /// The body bytes to put in a frame. Infallible in practice — every field
    /// of every type here is plain JSON data — and the one place that says so,
    /// rather than an `expect` at each of the construction sites.
    fn to_body(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("a server payload is plain JSON data")
    }

    /// Reads a body on its own, for a caller that already knows which kind it
    /// is holding.
    fn from_body(body: &serde_json::Value) -> Result<Self, PayloadError> {
        let parsed = Self::deserialize(body).map_err(|source| PayloadError::Malformed {
            expected: Self::KINDS,
            source,
        })?;
        parsed.check()?;
        Ok(parsed)
    }

    /// Reads a body out of the whole record that carried it.
    ///
    /// The piece check comes first and is not a convenience: a piece of a
    /// split record is `{"chunk": …}` whatever kind it belongs to, so without
    /// it a reader applied below rejoin would report a puzzling missing field
    /// instead of the fact that it is looking at half a record.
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

/// Absent, or present and of the right type — but never `null`.
///
/// `#[serde(default)]` alone would read an explicit null as absence, and the
/// two are different things on this wire. Absence is an older server that
/// predates a field; a null in a field this server either always writes or
/// omits entirely is a sender speaking a shape this one does not have. Paired
/// with `#[serde(default)]` this is called only when the key is present, so
/// the inner type's own refusal of null is what does the work.
///
/// Used only on the optional fields. Where the server does write a deliberate
/// null — a listing's `parent`, a chat ack's `reason`, an exit `code` — the
/// field is a plain `Option` and null is the value.
pub(crate) fn absent_or_typed<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// Whether a flag is off, for a field that is omitted rather than written as
/// `false`. Taken by reference because that is the shape
/// `skip_serializing_if` calls.
fn is_not_set(flag: &bool) -> bool {
    !*flag
}

/// A token that exists only to be matched against a request the device sent.
pub(crate) fn non_empty(field: &'static str, value: &str) -> Result<(), PayloadError> {
    if value.is_empty() {
        return Err(PayloadError::Empty { field });
    }
    Ok(())
}

/// The answer to a `stop`, a `resume` or a `forget`: one shape under three
/// kinds, because all three say the same three things.
///
/// `result` is an open string rather than a closed set. The words differ per
/// kind — a stop answers `stopped` or `interrupted`, a forget answers
/// `removed` — and a device that does not recognise one still has an
/// acknowledgement it can retire the pending request against, which is more
/// than a refusal would leave it with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandAck {
    /// The session this answers. Always written; tolerated absent on read.
    #[serde(default)]
    pub model_id: String,
    /// What the device correlates this against. Not replay defence.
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
/// retire the request on a result word it does not yet interpret. The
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
    /// The truthful outcome. Absent reads as not delivered, which is the safe
    /// direction: an undelivered message the device believes landed is words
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

/// The answer to a `launch`: an id when one started, a displayable reason when
/// none did. The two arms carry different keys, and neither writes the other's
/// as a null, so both are skipped when absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchAck {
    pub nonce: String,
    #[serde(default)]
    pub result: String,
    /// Present only when a resident started — a launch names no session until
    /// one exists, which is why this ack is the one that cannot carry the id
    /// in its envelope.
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
/// All three fields are required: an entry read with a gap in it is what
/// renders a row claiming an undefined number of sessions, and a listing is
/// refused whole rather than delivered with one bad row in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    /// Advisory occupancy; a launch rechecks it under the registry lock.
    pub sessions: u64,
    /// Directory mtime in ms since the epoch, or 0 when stat fails.
    pub modified: u64,
}

/// What one directory looks like to a device choosing where to launch — and,
/// on the same kind, what a browse that failed looks like.
///
/// The failure arm omits `root` and `here_sessions` outright, so requiring
/// either would refuse every browse failure: precisely the answer the operator
/// most needs to see. That is why they are optional here and the successful
/// arm's own completeness is not expressible in the type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    #[serde(default)]
    pub path: String,
    /// `None` at the root, which is how the app knows to offer no way up
    /// without computing containment itself — written as an explicit null, so
    /// this is a plain `Option`.
    #[serde(default)]
    pub parent: Option<String>,
    /// The resolved root used to render breadcrumbs. Absent on a failure.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub root: Option<String>,
    /// How many residents are already working in the directory being listed
    /// itself — not one of `entries`, which counts a child. Absent on a
    /// failure.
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
    /// The browse this answers. A device that sent none gets none back:
    /// inventing one would give the caller something to correlate against that
    /// correlates with nothing it asked for.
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

/// The liveness signal the kill switch is watched through.
///
/// `t` is required: leniency exists for a server that predates a field, and
/// nothing predates the only field this body has.
///
/// **A reader must not make delivery of the heartbeat conditional on parsing
/// it.** What proves the control plane is alive is that the frame arrived, not
/// what it said; a validator that dropped an unreadable heartbeat would take
/// the "kill switch may be down" warning down with it, and nothing would go
/// red — which is this system's most feared shape of failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heartbeat {
    /// Server clock, ms since the epoch.
    pub t: u64,
}

impl ServerPayload for Heartbeat {
    const KINDS: &'static [&'static str] = &[HEARTBEAT];
}

/// A task label is one compact path component, not a path or arbitrary prose.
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
/// `state` is an open string and not a closed set. Independent residents use
/// the control plane's lifecycle words; native residents use their normalized
/// native lifecycle. This crate's dependency graph is deliberately narrow and
/// under audit, and a state word this reader does not have is a newer server,
/// which the leniency rule says to tolerate rather than refuse a whole session
/// list over.
///
/// The words are **kebab-case** — `handed-off`, `handing-off`, `cancelled` —
/// not the snake_case of the `tunel` record subtypes. The two namespaces have
/// been reversed here before.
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
    /// When the resident last spoke — not when its state was written. The two
    /// are different facts and the map shows this one.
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
    /// Only where there is something to explain, so that a row without one
    /// does not make every reader handle a field almost no row carries.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub reason: Option<String>,
    /// How many requests this resident is blocked on. Omitted per row rather
    /// than sent as zero: sending zero everywhere would make an unrelated
    /// change to any one resident rewrite every other row's bytes, and the map
    /// is published only when its bytes change.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub pending_approvals: Option<u64>,
    /// Which harness this resident is, so the map can say so without opening
    /// it.
    #[serde(default, skip_serializing_if = "crate::harness::Harness::is_default")]
    pub harness: crate::harness::Harness,
    /// Who serves this resident's model, where it is not the harness's own
    /// vendor. Omitted for every other row, so their bytes do not change.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub provider: Option<crate::harness::Provider>,
    /// How full this resident's context is, as a whole percentage.
    ///
    /// Omitted rather than sent as zero, for the reason `pending_approvals`
    /// gives just above: the map is published only when its bytes change, and a
    /// field present on every row would rewrite every row whenever any one of
    /// them moved. Absent means "not reported", which is a different fact from
    /// nought and is drawn differently — a dash, never an empty ring.
    ///
    /// Deliberately not a `u8`. The harness documents its own figure as
    /// "0-100+", so a session past its window must not wrap to a small number.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub context_pct: Option<u16>,
    /// Tokens in use, for the sentence that names them.
    ///
    /// Present with `context_window` absent is a state, not an accident: a
    /// harness can report what it has used without saying how large its window
    /// is, and there is then no percentage to compute. That has to be
    /// distinguishable from a resident that never reported at all, because the
    /// two are explained to the operator with different sentences and
    /// explaining one with the other is a confident wrong answer. All four
    /// absent is "nobody reported"; this one alone is "somebody did, and could
    /// not say against what".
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
    /// Where the harness compacts itself, where it says so at all.
    ///
    /// Absent for every Codex row: that harness reports how full it is and not
    /// what it does about it, so the screen omits the line rather than
    /// inventing a number the code does not have.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub context_threshold_pct: Option<u16>,
    /// The model this resident's harness reported itself running, in the
    /// harness's own words and never translated.
    ///
    /// **Not `id`, which is the resident.** In this protocol `model_id` and
    /// `models` mean residents; this is the AI model behind one, and the two
    /// namespaces have been reversed here before.
    ///
    /// Omitted rather than always present, for the reason `pending_approvals`
    /// gives above: the map is published only when its bytes change. That costs
    /// nothing here, because the value is stable *between* switches — one
    /// harness re-reports the same string on every turn, so the map compares
    /// equal and nothing is published — and when it does move, the movement is
    /// exactly what the session list was asked to show.
    ///
    /// Absent means "not reported", which is a different fact from any value:
    /// it is what a shim older than this field looks like. The screen says so
    /// in a sentence rather than leaving a blank where a model name goes.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub harness_model: Option<String>,
    /// Which models this resident's harness offers, in its own vocabulary, so
    /// the picker draws a row per entry.
    ///
    /// Sent rather than derived. `harness_model` alone cannot answer this —
    /// one harness is offered aliases and reports full ids, so a list computed
    /// from the current value would be a guess drawn as a confident claim about
    /// what the operator is paying for.
    ///
    /// Static for a resident's life, so it never churns the map's bytes.
    /// Absent means "not reported" here too, and it is refused rather than
    /// guessed around: a resident that offered no list can be sent no model.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub harness_models: Option<Vec<String>>,
    /// Whether a stop for this resident is in flight right now.
    ///
    /// **Derived for display, and deliberately not a seventh lifecycle
    /// state.** The states are what the record on disk says, and a kill that
    /// has been ordered and not yet confirmed is a fact about the process that
    /// ordered it — it must not be written down, because a record claiming a
    /// resident is on its way down is exactly the claim nothing could take
    /// back if the ordering process died mid-kill. So it rides the row, is
    /// recomputed on every publish, and disappears with the process that
    /// holds it.
    ///
    /// Omitted rather than written as `false`, for the reason the counts and
    /// readings above are omitted: the row's bytes are what this map is
    /// compared and asserted on, and almost every row on almost every publish
    /// has nothing to say here. Absent and `false` are the same fact, and
    /// `#[serde(default)]` is what makes them the same value — there is no
    /// third state for this field to lose.
    #[serde(default, skip_serializing_if = "is_not_set")]
    pub stopping: bool,
    /// What is holding the stop up, in the words the operator is shown, where
    /// this side has positively observed something.
    ///
    /// Absent is the ordinary case and says nothing at all: almost every stop
    /// is over in well under a second, and a row that always carried a
    /// sentence would train the operator to stop reading it. It is filled in
    /// only from an observation — a unit still `deactivating` long after the
    /// signal — never from the mere fact that a stop was asked for.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub stopping_note: Option<String>,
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
/// false until its own behavior has been established.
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
/// `models` is required and refused whole if any row is unreadable. Half a
/// session list is worse than none: a resident missing from the map is one the
/// operator cannot reach the stop control for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    pub models: Vec<ModelRow>,
    /// Current capacity warnings, repeated on every map until recovery.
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

/// What became of a compact the operator asked for.
///
/// The words are separate because they are separate facts the operator acts on
/// differently. `Busy` means the harness was mid-turn and nothing was
/// attempted, so asking again in a moment works. `Unanswered` is this server's
/// own word and never a harness's: a resident whose shim predates the deploy
/// that introduced the instruction drops it and says nothing, so silence has to
/// become an outcome somewhere. Neither is `Failed`, which means the harness
/// tried and could not.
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
    /// The harness's own sentence, where it gave one. Claude answers a refused
    /// compaction with prose — "Not enough messages to compact." was measured
    /// on 2.1.251 — and that says more than any word this side would put in its
    /// place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ServerPayload for CompactAck {
    const KINDS: &'static [&'static str] = &[COMPACT_ACK];
}

/// What became of a model switch the operator asked for.
///
/// [`CompactResult`]'s words, and separate for the same reason: the operator
/// acts on each differently. `Busy` means the harness was mid-turn and nothing
/// was attempted, so tapping again in a moment works — it is not a failure and
/// must not be drawn as one. `Refused` is decided before any harness is asked,
/// by the control plane, over a model this resident does not offer. `Failed`
/// is the harness having tried and not managed it. `Unanswered` is this
/// server's own word and never a harness's: a shim that predates the deploy
/// carrying the instruction drops it and says nothing, so silence has to become
/// an outcome somewhere.
///
/// `Accepted` rather than a past tense, because on one harness the switch is a
/// parameter of a turn that has not been started yet — a request the harness
/// took, not a model it is already running. What it is running is reported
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
/// `model_id` is the *resident*; the model that was asked for is not echoed
/// here, because the phone is holding the request it is waiting on and the
/// nonce is what matches the two up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessModelAck {
    pub model_id: String,
    pub nonce: String,
    pub result: HarnessModelResult,
    /// The sentence to show, where there is one, and it comes from whoever
    /// knew the reason. On a `Failed` that is the harness's own prose, carried
    /// for the reason [`CompactAck::detail`] carries it: it says more than any
    /// word this side would put in its place. On a `Refused` it is the control
    /// plane's, distinguishing a model that is not on this resident's list from
    /// a resident that reported no list at all — two different facts, because
    /// the second is answered by restarting the session and the first is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ServerPayload for HarnessModelAck {
    const KINDS: &'static [&'static str] = &[HARNESS_MODEL_ACK];
}

/// Where an offered model runs: on this computer, or in Ollama's cloud.
///
/// A closed set, because the phone draws each as its own tag and a word it has
/// no tag for is not a place it can say anything true about. Only the Ollama
/// row sets one; the other harnesses' models carry none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelPlace {
    Local,
    Cloud,
}

/// One model a launch can start on.
///
/// `id` is the canonical run name: what a launch carries, what the recents
/// store, what the offer is checked against. `label` is what the wheel shows,
/// and differs from `id` only where the catalogue's own name is shorter than
/// the run name (an Ollama cloud model).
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
/// wheel opens on when nothing has been used yet: the harness's own default,
/// which only the server knows (a Codex configuration, say), so it travels
/// here rather than being guessed on the phone.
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
    /// The source of the list did not answer. `models` is then empty, which is
    /// a different fact from a source that offers nothing.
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
/// those describe the boundary turning away a malformed or replayed command,
/// and this launch read perfectly and was refused for what it asked. The
/// phone holds a sentence for each word, and the conformance vectors mint an
/// exemplar per word so the two cannot drift. Most launch refusals still carry
/// a sentence the server wrote; this set holds only the words that have none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchRefusal {
    /// The model the launch named is not in that row's current offer.
    ModelNotOffered,
}

impl LaunchRefusal {
    /// Every word, for the conformance generator to walk.
    pub const ALL: [LaunchRefusal; 1] = [LaunchRefusal::ModelNotOffered];

    /// The word on the wire. Its own method, as `RefusedCommand::as_wire` is,
    /// so a rename here cannot move a word the phone matches on.
    pub fn as_wire(&self) -> &'static str {
        match self {
            LaunchRefusal::ModelNotOffered => "model_not_offered",
        }
    }
}

/// A resident's harness ended.
///
/// `model_id` is tolerated absent, unlike the correlation tokens on the acks.
/// The frame's own envelope names the session as well, so this copy is a
/// convenience rather than the thing the record is filed under, and the rule
/// this module states — required only where absence leaves the frame unusable
/// — does not reach it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResidentExited {
    #[serde(default)]
    pub model_id: String,
    /// The harness's exit code, or `null` where the end was observed as a
    /// connection closing and no code was reported. Written as an explicit
    /// null on that path, so this is a plain `Option`.
    #[serde(default)]
    pub code: Option<i32>,
}

impl ServerPayload for ResidentExited {
    const KINDS: &'static [&'static str] = &[RESIDENT_EXITED];
}

/// The answer to an `approval_response`.
///
/// The one ack that answers something other than "the thing you asked for": a
/// phone can hold several cards for one session at once, so it names the
/// request as well as the nonce, and both are required for the same reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalAck {
    #[serde(default)]
    pub model_id: String,
    pub request_id: String,
    pub nonce: String,
    /// `resolved`, `stale`, `undelivered`, `busy` or `invalid`. Open for the
    /// reason [`CommandAck::result`] is: a word a device does not know still
    /// retires the pending tap.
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

/// Which sessions one device asked to be told about.
///
/// Synthesised per device by the tunnel rather than read out of a channel log,
/// which is why the frame carrying it claims no sequence. The ids are sorted,
/// so a device comparing this against what it holds does not redraw under the
/// user's fingers on an identical answer. An absent list is a device with
/// nothing turned on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotifyState {
    #[serde(default)]
    pub models: Vec<String>,
}

impl ServerPayload for NotifyState {
    const KINDS: &'static [&'static str] = &[NOTIFY_STATE];
}

/// A command the server turned away that had no session to be recorded
/// against, so it rides `control` instead of a trace.
///
/// Two machine words and nothing else, and that is the security property: the
/// refused frame's own bytes do not travel. A parser's account of what was
/// wrong names the offending field, and on an unknown field in a signed
/// payload that name *is* the sender's text — so what reaches the operator is
/// a word from a closed set this server minted. [`Refused::new`] is how it is
/// built, and the plain fields exist so a reader can hold one.
///
/// **Both are required**, unlike almost everything else here: a refusal that
/// cannot say which command, or why, is a line on the operator's list naming
/// nothing, and the whole point of the record is that they are told.
///
/// **The words themselves are open strings**, for the reason
/// [`ModelRow::state`] is: a word this reader does not have is a newer server,
/// and refusing a whole refusal over one would leave the operator with the
/// silence the record exists to end. Which words have a sentence to draw is
/// decided where the sentences live, on the phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    /// Which command was turned away — [`crate::link::RefusedCommand`]'s wire
    /// word.
    pub command: String,
    /// Why — [`crate::link::RefusalReason`]'s wire word. The class of
    /// malformation, never the field that carried it.
    pub because: String,
    /// The refused command's own nonce, where the refusal read one from a
    /// verified, parsed payload and it is short lowercase hex — see
    /// [`crate::link::carried_nonce`]. It is how the device that asked tells
    /// its refusal from another device's, since a refusal on `control` names
    /// no session. Absent on everything else, and on every record written
    /// before it existed.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub nonce: Option<String>,
}

impl Refused {
    /// Mints a refusal from the two closed sets it crosses the internal link
    /// as.
    ///
    /// The words come from each enum's own `as_wire`, not from a `serde`
    /// derive over its variant names: they are read back out of a durable
    /// trace months later and must not move when a variant is renamed.
    pub fn new(command: crate::link::RefusedCommand, because: crate::link::RefusalReason) -> Self {
        Self {
            command: command.as_wire().to_string(),
            because: because.as_wire().to_string(),
            nonce: None,
        }
    }

    /// The same refusal carrying the refused command's nonce, if it is one
    /// [`crate::link::carried_nonce`] lets travel; any other value is dropped.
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

/// One name in a directory inside a resident's own working directory.
///
/// All four fields are required, for the reason [`Entry`]'s three are: an entry
/// read with a gap in it renders a row claiming a file is an undefined number of
/// bytes, and a listing is refused whole rather than delivered with one bad row
/// in it.
///
/// `kind` is an open string — `dir` or `file` today — and not a closed set, for
/// the reason [`ModelRow::state`] is. A word this reader does not have is a
/// newer server, and a directory the operator cannot see at all is a worse
/// answer than a row whose icon is wrong.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub kind: String,
    /// Bytes for a file. A directory's own size is whatever the filesystem
    /// reports for it, which is not a count of what is inside.
    pub size: u64,
    /// Modification time in ms since the epoch, or 0 when stat fails.
    pub modified: u64,
}

/// One directory inside a resident's working directory, as the phone reads it —
/// and, on the same kind, what a read that failed looks like.
///
/// Distinct from [`Listing`], which answers the launch picker: that one counts
/// residents per directory and shows directories only, because it exists to
/// choose a place to start work in. This one shows every name.
///
/// `path` is **relative to the session root**, and `""` is the root itself. An
/// absolute path here would put a directory the phone may not reach into the
/// bytes it holds, and the app is not the thing that decides containment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListing {
    #[serde(default)]
    pub model_id: String,
    /// Present for a native conversation file request; records the measured
    /// execution scope and the owner whose verified root was used/refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeFileMetadata>,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub entries: Vec<FileEntry>,
    /// How many entries were left out because the listing was capped, omitted
    /// when nothing was. A count rather than a flag, because what the operator
    /// needs to know about a directory showing 500 of its names is how much of
    /// it they are not looking at — and omitted rather than sent as zero, so
    /// that the ordinary listing is not every reader's special case.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub truncated: Option<u64>,
    /// Why the read failed, when it did. The failure arm carries no entries,
    /// which is why the vector is not required.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub error: Option<String>,
    /// The read this answers. A device that sent none gets none back, for the
    /// reason [`Listing::nonce`] gives.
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

/// A window of one file's text, and enough about the whole file for the rail to
/// place it.
///
/// The window is a **byte range snapped outward to a character boundary**, never
/// a range of lines: one minified line of several megabytes is routine in a
/// resident's directory, and a window that must both start and end on a line
/// boundary cannot advance past one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileWindow {
    #[serde(default)]
    pub model_id: String,
    /// Present for a native conversation file request; records the measured
    /// execution scope and the owner whose verified root was used/refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeFileMetadata>,
    /// Relative to the session root, as [`FileListing::path`] is.
    #[serde(default)]
    pub path: String,
    /// The whole file's size, so the rail can size itself without a second
    /// round trip.
    ///
    /// Required, with [`Heartbeat::t`]'s reasoning: leniency here exists for a
    /// server that predates a field, and nothing predates a field of a type
    /// that did not exist before this round. What it costs to default is not
    /// symmetric with what it costs to refuse — see [`FileWindow::offset`].
    pub total: u64,
    /// Where this window starts in the file.
    ///
    /// **Required, and the one field here where defaulting would be a defect
    /// rather than a leniency.** Zero is a legitimate value — it is the top of
    /// the file — so an absent `offset` read through a default is
    /// indistinguishable from a window that really does start at the
    /// beginning. A reader would draw the middle of a file as its opening
    /// lines, position the rail at the top, and be wrong about it silently.
    /// That is the exact shape of the three defects the typed boundary was
    /// built to end: a field absent, defaulted, and acted on with nothing
    /// observably breaking.
    pub offset: u64,
    /// How many bytes of it this window covers. Not the length of `text` in
    /// characters, and not its length after JSON escaping.
    ///
    /// Required for [`FileWindow::offset`]'s reason: the reader adds it to the
    /// offset to ask for the next window, so a defaulted zero does not read as
    /// a short window — it reads as a rail that cannot advance.
    pub length: u64,
    /// The 1-based line number of the window's first line, where the server
    /// counted. Absent above the line-count ceiling, where the reader shows a
    /// percentage instead — absent rather than zero, because a 1-based number
    /// has no value that means "unknown".
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub first_line: Option<u64>,
    #[serde(default)]
    pub text: String,
    /// `not_text`, `unreadable` or `too_large` — set **instead of** `text`. A
    /// machine word the app writes a sentence from, for the reason
    /// [`Refused::because`] is one: which words have a sentence is decided where
    /// the sentences live, so an unknown one is still a refusal the operator is
    /// told about rather than a body nobody can read.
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
/// side so a vector exemplar can be minted for each, and the app's sentence
/// table is held to it in both directions.
pub const FOUND_TRANSCRIPT_REFUSALS: &[&str] = &[
    "no_session_id",
    "no_transcript_yet",
    "gone",
    "not_saved",
    "unreadable",
    "busy",
];

/// One page of a found Claude Code conversation, read-only, answered to the
/// one device that asked and never stored.
///
/// `from` and `end` are byte offsets into the transcript, both line starts:
/// the first line served and the line after the last. The app asks for older
/// lines `before` a `from` and newer ones `after` an `end`. `size` is the file
/// as the server saw it. All three are required for [`FileWindow::offset`]'s
/// reason: zero is a real position, so a defaulted one would be a page drawn
/// in the wrong place with nothing observably breaking.
///
/// Unknown fields are tolerated, as on every body here: no server body is
/// signed, and leniency is what lets the protocol grow without a version bump.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundTranscript {
    /// The found row's id, `found/<owner>/<pid>-<starttime>`.
    pub model_id: String,
    /// Live-shaped records, oldest first. Empty when refused. Each is
    /// `{"type", "message", "timestamp", "typed"}`: `typed` is true only on a
    /// `user` record a person typed, as opposed to what the harness or a
    /// driving program put into the conversation, so the app draws only those
    /// as prompts and folds the rest as context.
    pub records: Vec<serde_json::Value>,
    pub from: u64,
    pub end: u64,
    pub size: u64,
    /// How many lines were stepped over because one alone would not fit a
    /// frame. Omitted when there were none.
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub too_large: Option<u64>,
    /// One of [`FOUND_TRANSCRIPT_REFUSALS`], set instead of records. An open
    /// string on the reading side, for [`FileWindow::refused`]'s reason.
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

/// A minted preview capability: the app frames `preview/<token>` and the
/// server redeems it as many times as asked for while it lives — a reload is
/// a second GET, and a PDF viewer pages a document by byte range, so one
/// document is many requests, not one.
///
/// `token` is required and checked non-empty, and it is the one field here that
/// is a capability rather than a description — an empty one redeems nothing, and
/// a body that names none leaves the app with a URL it cannot build. `kind` is
/// required too and is a closed set of one, `pdf`: the app hands the token to
/// the engine's own PDF viewer, so a body naming any other kind describes a
/// document nothing serves, and it is refused here and by the app's parser.
///
/// The token is **not bound to a device and cannot be**: nothing identifies a
/// device on a plain GET. Possession inside the expiry window is the whole
/// defence on that route, which is why the body carries no expiry for a reader
/// to reason about — the server holds it, and a reader that computed its own
/// would be answering a question it is not the authority on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewReady {
    #[serde(default)]
    pub model_id: String,
    /// Present when a native conversation's file was previewed from its
    /// verified execution-owner root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeFileMetadata>,
    pub token: String,
    /// `pdf`, and nothing else is accepted.
    pub kind: String,
    #[serde(
        default,
        deserialize_with = "absent_or_typed",
        skip_serializing_if = "Option::is_none"
    )]
    pub nonce: Option<String>,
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

/// Parent-owned delegation bookkeeping. The original envelope stays
/// inspectable; only positively bound immediate children become route links.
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
/// Every field is decided by the server and none of it is derivable on the
/// phone: each is a statement about what *this* server can do — which device
/// the connection belongs to, whether a tunnel address is on record, what to
/// type at the desk instead — so a reader that recomputed one would be
/// answering a question it is not the authority on.
///
/// **Everything but `note` is required**, which is stricter than this module's
/// rule reads at first glance and is the same reasoning [`Entry`] and
/// [`FileEntry`] carry: a row read with a gap in it draws a name-less line, or
/// a revoke control decided by a default. Both guesses about `revocable` are
/// wrong in a way the operator pays for — `true` offers a slide that cannot
/// work, `false` withholds one that would — and `this_one` decides whether the
/// row is the phone in the operator's hand. The reader half of this pair drops
/// a row it cannot read and shows the rest of the listing; this side refuses
/// the body, and the vectors declare that asymmetry rather than smoothing it
/// over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRow {
    pub device_id: String,
    pub name: String,
    /// The leading characters of the device's signing key — what the operator
    /// reads off the phone and types at the desk. Compared whole, never by
    /// prefix, wherever it is compared.
    pub fingerprint: String,
    pub enrolled_at: u64,
    /// The phone in the operator's hand, decided from the Noise session and
    /// never from anything a device sent.
    pub this_one: bool,
    /// Whether a tap on this row can take the device's access away
    /// *completely* — which needs a tunnel address on the record, since a full
    /// removal includes the WireGuard peer.
    pub revocable: bool,
    /// What to do instead, for a row a phone cannot revoke.
    ///
    /// Written as an explicit null when there is nothing to say, so the shape
    /// does not change between rows — hence a plain `Option` rather than a
    /// skipped one. Tolerated absent all the same, which is what a server
    /// older than the field looks like.
    #[serde(default)]
    pub note: Option<String>,
    /// When this device last connected, in unix milliseconds; zero means
    /// unknown. Defaulted, so a server older than the field reads as unknown.
    #[serde(default)]
    pub last_seen_at: u64,
}

/// Every phone enrolled on this server, as the asking phone reads it.
///
/// `devices` is required and the body is refused whole if any row is
/// unreadable, for [`Activity`]'s reason: half a listing is a device the
/// operator cannot see the revoke control for, and they have no way to tell
/// that from a device that is already gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceList {
    pub devices: Vec<DeviceRow>,
}

impl ServerPayload for DeviceList {
    const KINDS: &'static [&'static str] = &[DEVICE_LIST];
}

/// What became of a `revoke_device`.
///
/// **Always sent, whatever the outcome, and always carrying the nonce the
/// device signed.** The phone is holding that nonce against a spinner on one
/// row; an outcome that reached it as no frame, or as one naming no nonce,
/// leaves that sheet waiting for ever. So `nonce` is required and checked
/// non-empty, and so is `device_id` — the row the answer is about.
///
/// `ok` is required and defaulted in neither direction. It is the one answer
/// that says whether a device still has access to this server, and a body
/// whose outcome cannot be read must resolve nothing rather than resolve it
/// optimistically: `true` by default would draw a removal that did not happen,
/// and `false` by default would send the operator to the desk over a device
/// that is already gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeAck {
    pub nonce: String,
    pub device_id: String,
    /// `true` for one outcome only — the one where every step ran.
    pub ok: bool,
    /// Why not, when it was not: this server's own closed word, or the root
    /// helper's carried verbatim.
    ///
    /// An **open string**, for [`Refused::because`]'s reason. The helper's
    /// refusals are about the tunnel and this server's are about itself, so
    /// they are never collapsed into one vocabulary, and a word the phone has
    /// no sentence for still reaches the operator as the only account of the
    /// refusal there is.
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

/// One usage window as a harness reported it: how much of it is used, and when
/// it starts again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    /// The share used, in whole percent, as the harness reported it — rounded
    /// to the nearest whole number and never below zero. Not capped at 100:
    /// a harness reporting more than the whole window has said something the
    /// phone should be able to show.
    pub pct: u32,
    /// When the window resets, in unix milliseconds.
    pub resets_at_ms: i64,
}

/// What one harness answered about its usage limits.
///
/// **A window is absent rather than zero when it was not reported.** Nought
/// is a confident claim about an unused window; "this harness did not say" is
/// a different fact, and the phone draws a dash for it. `error`, when set, is
/// the sentence the operator reads about why there is no number, and a body
/// carrying one carries no window from an earlier check: a stale number
/// presented as current is the failure this shape exists to rule out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<Window>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<Window>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When this harness was asked, in unix milliseconds.
    pub checked_at_ms: i64,
}

/// The answer to a `usage_limits`: one entry per harness, always both.
///
/// Sent to the asking device alone and never stored — the `read` pattern —
/// because it is an account's state at one moment rather than something that
/// happened to a resident.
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
/// The one device-to-server body here, and **unsigned**: it only ever takes
/// something away that the same device's signed `open_app` started, authenticated
/// by the session like `notify`. `screen` is what the phone's `open_app` named,
/// so a late close of an older screen cannot stop a newer one opened since.
/// Unknown fields are tolerated, as on every unsigned body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseApp {
    pub model_id: String,
    pub path: String,
    pub screen: String,
}

impl CloseApp {
    /// Reads a body the device sent. Nothing is empty that names a target.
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

/// A device naming itself. **Unsigned**, and the device is the session's, never
/// anything in this body, as with `notify`. The registry trims and bounds the
/// name; this only reads it. Unknown fields are tolerated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameDevice {
    pub name: String,
}

impl RenameDevice {
    /// Reads a body the device sent.
    pub fn from_body(body: &serde_json::Value) -> Result<Self, PayloadError> {
        Self::deserialize(body).map_err(|source| PayloadError::Malformed {
            expected: &[RENAME_DEVICE],
            source,
        })
    }
}

/// Why a rename was turned away. Closed.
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

    /// The word on the wire.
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

/// An app is open: the phone may frame `origin`.
///
/// `started` is whether this open started the process (the frame must load
/// afresh) rather than finding it already running. `nonce` echoes the
/// `open_app` this answers.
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

/// A command the control plane could not carry out and had no answer of its
/// own kind for: the worker pool was full, the body could not be read, or no
/// handler exists for the kind. The device ends whichever request holds
/// `nonce` the way that request's own deadline would have, at once rather
/// than after waiting it out.
///
/// No reason travels. Nothing on the phone would read one, since the outcome
/// shown is the deadline's, and the server's log is where the reason is
/// written. `command` is the frame kind refused, for that log and for a
/// reader of the wire; the phone correlates by `nonce` alone.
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
/// This and the two byte bounds below are the frame's, not round numbers
/// under it. The widest request these admit and the widest answer to it each
/// serialize to one frame of at most [`crate::frame::MAX_FRAME_BYTES`], with
/// the direct envelope's resident id absent, counters at their widest, and
/// every string at its worst JSON escaping. One more of any of the three
/// would not. `proto/tests/payload.rs`
/// measures both frames, so changing one number means re-deriving the others.
pub const MAX_RESOLVE_CANDIDATES: usize = 32;

/// The longest one candidate may be, in bytes.
///
/// Narrower than [`MAX_RESOLVED_PATH_BYTES`] because a candidate is whatever
/// a harness wrote: nothing keeps a control character out of it, and JSON
/// writes one as six bytes where a resolved path's widest character is two.
pub const MAX_RESOLVE_CANDIDATE_BYTES: usize = 289;

/// The longest root-relative path an answer may carry, in bytes. A file whose
/// path is longer, or holds a control character, is answered `null`: the
/// device is told it is not a link, never handed half a path.
pub const MAX_RESOLVED_PATH_BYTES: usize = 875;

/// The widest correlation nonce a device may put on a request whose answer
/// echoes it, and the one home of that width.
///
/// An answer that echoes a nonce was measured to fit a frame with the nonce at
/// this width, so every place that bounds one names this constant: `tunneld`
/// refuses a wider nonce at the boundary on `read`, `found_transcript`,
/// `resolve_paths` and `finished_children`; `tunel-cp`'s reader measures a
/// window with its stamped fields at this width; [`ResolvePaths`],
/// [`ResolvePathsAnswer`] and the `finished_children` pair check it here. A
/// [`ResolvePaths`] also holds its resident id to it, because the answer is
/// measured with the id at the same width.
pub const MAX_NONCE_BYTES: usize = 128;

/// A device asking which of `candidates` name exactly one file under a
/// resident's file root.
///
/// **Unsigned**, like `read`: it changes nothing, and its answer goes only to
/// the device the session names. Unknown fields are tolerated, as on every
/// unsigned body. A candidate is not interpreted here. It may be empty, hold
/// a line suffix or be no path at all, and each of those is answered `null`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvePaths {
    pub model_id: String,
    pub nonce: String,
    pub candidates: Vec<String>,
}

impl ResolvePaths {
    /// Reads a body the device sent.
    pub fn from_body(body: &serde_json::Value) -> Result<Self, PayloadError> {
        let parsed = Self::deserialize(body).map_err(|source| PayloadError::Malformed {
            expected: &[RESOLVE_PATHS],
            source,
        })?;
        parsed.check()?;
        Ok(parsed)
    }

    /// The bounds that keep this request, and the answer to it, inside one
    /// frame each.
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
    /// Whether `path` is one an answer may carry: a non-empty relative path
    /// that never climbs, at most [`MAX_RESOLVED_PATH_BYTES`] long, with no
    /// control character. The writer answers `null` for anything else.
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
/// Exactly one of two things. `busy` means nobody looked, and says nothing
/// about any candidate. Otherwise `results` holds one entry per candidate in
/// the order asked: a path, or `null` for a candidate that is not a link.
/// The two are kept apart on the wire because an empty or all-null list read
/// in place of `busy` would be a decision about the disk that nothing made.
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
    /// The server had no worker free to look at the disk.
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
/// escaping, the ids form still serializes as one complete inbound frame.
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
    /// Reads exactly one request form. Unknown additive fields are tolerated,
    /// but carrying keys from both forms is not: otherwise `ids` could be
    /// silently ignored and read as a list request.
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

/// A listed activity row. `slim` means only display/free-text strings were
/// shortened to keep this complete row inside one frame.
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
/// is present; `total` belongs to the paged-list form.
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
