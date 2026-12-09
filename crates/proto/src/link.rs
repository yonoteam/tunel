use crate::frame::Frame;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CpToTun {
    Deliver {
        channel: String,
        frame: Frame,
    },
    History {
        device_id: String,
        channel: String,
        frames: Vec<Frame>,
        /// Echoed from the [`TunToCp::RangeRequest`] this answers; see the
        /// field of the same name on [`Self::Tail`].
        #[serde(default)]
        ask: u64,
    },
    /// The answer to a `TunToCp::TailRequest`: the newest records the store
    /// holds for a channel, oldest first, and the span the store holds that
    /// `frames` does not cover.
    ///
    /// A separate variant from `History` all the way to the phone. `History`
    /// answers a range request, and the app takes the highest sequence a
    /// `History` carries as the end of the older interval it asked for. A tail
    /// carries the newest sequences in the channel, so an app that read a tail
    /// as history would treat older records it never received as loaded.
    Tail {
        device_id: String,
        channel: String,
        frames: Vec<Frame>,
        /// The inclusive span the store holds and `frames` does not carry.
        ///
        /// Both are zero when nothing older exists. A span claimed for records
        /// that were never written produces an older interval that can never be
        /// filled: every range request for it returns empty, because no
        /// records on disk answer it.
        missing_from: u64,
        missing_to: u64,
        /// The request this answers. The value is minted by `tunneld` and
        /// echoed unchanged by the control plane, which does not interpret
        /// it. The value `0` means uncorrelated: an older peer on either side
        /// writes `0`, and `tunneld` delivers such an answer by the route it
        /// uses for every uncorrelated answer.
        #[serde(default)]
        ask: u64,
    },
    /// One frame for one device, delivered and never stored.
    ///
    /// The `Deliver` variant does not fit an answer that is not part of the
    /// operator's record. It first appends to the control-channel log, which
    /// nothing prunes and which is read whole into memory on the first append
    /// after every restart, and the hub then broadcasts the frame to every
    /// device subscribed to `control`, which is every device. An answer
    /// carrying file contents sent that way would leave a permanent second
    /// copy in the trace store and would be sent over every other phone's
    /// link.
    ///
    /// This variant uses the route `History` and `Tail` use: `tunneld` looks
    /// the device up in `app.direct` and sends the frame there. It differs
    /// from them only in carrying an arbitrary frame instead of a channel's
    /// records, so a new per-device answer needs no link variant of its own.
    Direct {
        /// Taken from the session that asked, never from a frame body, as
        /// for [`TunToCp::TailRequest`]: a body that could name the device
        /// would let one enrolled phone address another phone's link.
        device_id: String,
        frame: Frame,
    },
    /// A preview capability was minted for one device: the token the phone
    /// will put in a URL, and the kind of file the token serves.
    ///
    /// This message announces the capability and changes no state. The
    /// descriptor and the token reach `tunneld` on the handoff socket, where
    /// the store that redeems them lives. This message says only which phone
    /// to notify and with what. `tunneld` turns it into a `preview_ready`
    /// frame on that one device's link.
    ///
    /// It is a separate variant rather than a [`Self::Direct`] carrying a
    /// frame the control plane built, so that `tunneld` can recognise a
    /// capability announcement by its type: `tunneld` builds the frame, on the
    /// channel it chooses, from separately named fields.
    PreviewMinted {
        /// Taken from the session that asked, never from a frame body, as for
        /// [`Self::Direct`]. The rule matters most here because this is a
        /// capability: a body that could name its own recipient would let one
        /// enrolled phone have a token for another phone's file delivered to
        /// its own link.
        device_id: String,
        /// The session the file belongs to, echoed so the phone can show the
        /// answer on the screen that asked.
        model_id: String,
        /// The capability: 32 bytes of OS randomness, hex-encoded.
        token: String,
        /// Decided by the file's first bytes. It stays a string on this link so that a line
        /// from an older control plane naming another kind parses and is
        /// refused where the frame is built, rather than dropped as unreadable.
        kind: String,
        /// The correlation token the request carried, if any. A preview
        /// mints a URL rather than acknowledging a command, so a request
        /// without a nonce is answered without one, and no nonce is invented.
        nonce: Option<String>,
        /// Native file provenance when this preview used an owner's verified
        /// root. Absent for independent residents and from older control
        /// planes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native: Option<crate::payload::NativeFileMetadata>,
    },
    /// An app is open. Sent to the one connection that asked. The message
    /// names the connection because the opener is a connection, not a device:
    /// a phone with Safari and the installed app open has two connections.
    AppReady {
        device_id: String,
        conn: u64,
        #[serde(default)]
        nonce: Option<String>,
        model_id: String,
        path: String,
        name: String,
        /// The public port `tunneld` must relay to the app's loopback port.
        port: u16,
        started: bool,
        #[serde(default)]
        manifest: Option<bool>,
    },
    /// An app did not open; see [`crate::app::AppRefusal`].
    AppRefused {
        device_id: String,
        conn: u64,
        #[serde(default)]
        nonce: Option<String>,
        model_id: String,
        path: String,
        reason: crate::app::AppRefusal,
        #[serde(default)]
        detail: Option<String>,
    },
    /// The app on `port` has stopped, so `tunneld` must release the listener.
    /// A listener left open would relay to whatever process next binds that
    /// loopback port.
    AppStopped {
        port: u16,
    },
    Notify {
        device_id: Option<String>,
        /// The session the notification concerns, if any. `tunneld` uses it
        /// to deliver only to the devices that opted into this session rather
        /// than to every subscribed device. `None` is a notification about the
        /// server itself (the trace store, the daemon), which every subscribed
        /// device receives.
        model_id: Option<String>,
        /// Serialized as the bare word. A word this build does not list
        /// decodes as `NotifyKind::Unrecognised`, so a `tunneld` older than
        /// the control plane still accepts the message.
        kind: crate::push::NotifyKind,
        /// The resident's display name, carried inside the encrypted push.
        /// Older control planes omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TunToCp {
    Inbound {
        device_id: String,
        frame: Frame,
    },
    RangeRequest {
        device_id: String,
        channel: String,
        from_seq: u64,
        to_seq: u64,
        from_part: u32,
        /// Minted by `tunneld` and echoed unchanged on the `History` that
        /// answers. The control plane does not interpret it. The value `0`
        /// means uncorrelated.
        #[serde(default)]
        ask: u64,
    },
    /// A device subscribed to a channel and asked for its last `tail` records.
    ///
    /// The control plane answers from the store, not from `tunneld`'s
    /// in-memory ring. The ring holds only the frames `tunneld` has carried
    /// since it started. After a restart, which every deploy performs, a quiet
    /// channel is absent from the ring, and an absent channel replays as
    /// complete and empty: no records, and no gap marking the missing ones.
    ///
    /// Not a device capability. `tunneld` constructs this from a subscribe it
    /// has already accepted and takes the device from the session, so no field
    /// a phone sends selects which device receives the reply.
    TailRequest {
        device_id: String,
        channel: String,
        after_seq: u64,
        tail: u64,
        /// Minted by `tunneld` and echoed unchanged on the `Tail` that
        /// answers. The control plane does not interpret it. The value `0`
        /// means uncorrelated.
        #[serde(default)]
        ask: u64,
    },
    /// A verified signed `open_app`, with the connection that sent it and the
    /// origin `tunneld` serves the app under. The whole signed frame is
    /// carried because the control plane verifies it and spends the nonce
    /// itself.
    OpenApp {
        device_id: String,
        conn: u64,
        frame: Frame,
        tunel_origin: String,
    },
    /// The phone left an app screen. Unsigned. The frame carries a
    /// [`crate::payload::CloseApp`] body.
    CloseApp {
        device_id: String,
        conn: u64,
        frame: Frame,
    },
    /// A connection closed. The control plane may stop any app that
    /// connection was opening or holding open once the app's disconnect grace
    /// period passes.
    ConnectionGone {
        conn: u64,
    },
    /// `tunneld` could not relay the app on `port` (it could not bind, or the
    /// peer is not one it serves), so the control plane stops it.
    AppRelayFailed {
        port: u16,
        reason: crate::app::AppRefusal,
    },
    /// Sent when `tunneld` refuses a frame at the trust boundary, so that the
    /// control plane can write the refusal into the operator's trace.
    ///
    /// The refused frame is **not** carried and is not forwarded: the boundary
    /// that exists to stop a malformed command does not pass it one hop
    /// further. Only a description of the refusal is sent.
    ///
    /// It is a message rather than a direct write because `tunneld` is a
    /// system unit in a different trust domain and cannot take the control
    /// plane's registry file lock, under which each trace mark still to be
    /// written is recorded. Recording only the control plane's own refusals
    /// instead would omit exactly the malformed commands from the trace.
    ///
    /// A separate variant from [`TunToCp::Inbound`], never an extension of
    /// it. `Inbound` carries a frame a device is permitted to send, and
    /// `Refused` carries only the fact that a frame was refused.
    Refused {
        /// The device whose session sent the refused frame, taken from the
        /// session and never from the frame body, for the reason the `notify`
        /// arm states. The value ends up in a trace the operator reads, and a
        /// body that could name the device would let one enrolled phone write
        /// a record attributed to another.
        device_id: String,
        /// A closed set, so no text from the
        /// refused frame reaches a trace through this field.
        command: RefusedCommand,
        /// Also a closed set, for the same reason: a
        /// parser's error string names the offending field, and for an
        /// unknown field that name is the sender's bytes verbatim.
        reason: RefusalReason,
        /// The session the record belongs to, when the refused frame named one
        /// whose shape the boundary could check.
        ///
        /// `None` when the frame named no session, or named one that is not a
        /// well-formed model id. A malformed `launch` has no trace to write
        /// into, and the control plane, not the refused frame, decides where
        /// its record goes.
        ///
        /// **The control plane must resolve this against the registry rather
        /// than trust it.** The value comes from the frame envelope. The
        /// boundary's shape check restricts it to a character set but does not
        /// make it an existing session.
        model_id: Option<String>,
        /// The refused command's nonce, read from its verified and parsed
        /// payload and kept only when [`carried_nonce`] allows it. `None` for
        /// a payload that did not parse, and from a `tunneld` older than the
        /// field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nonce: Option<String>,
    },
}

/// A command the boundary can refuse: the `refused_as` word of a
/// [`crate::command::CommandKind::spec`] row, which every signed kind has,
/// plus the two unsigned kinds that change state. The table defines the count.
/// A number written here would be a second copy that nothing updates.
///
/// Deliberately not every kind a device may send. The boundary cannot refuse a
/// kind it does not check, and a variant for one would name a refusal that no
/// code produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusedCommand {
    DictateBegin,
    Stop,
    ApprovalResponse,
    Launch,
    Resume,
    Forget,
    ForgetMany,
    CancelNative,
    Chat,
    Notify,
    DeployResponse,
    DeployEnroll,
    Preview,
    Compact,
    SetHarnessModel,
    RevokeDevice,
    UsageLimits,
    LaunchModels,
    OpenApp,
    RootResponse,
    WriteFile,
}

impl RefusedCommand {
    /// Every command, so the two conformance generators iterate over this
    /// list rather than one kept in step by hand. A word with no exemplar is
    /// never checked against the phone's table.
    ///
    /// Pinned by `the_refusal_vocabularies_are_closed_lists`
    /// (`proto/tests/vectors.rs`), whose match has no catch-all arm: a variant
    /// added to the enum and not to this list fails that test **to compile**.
    /// Asserting the array's length would check nothing, because the length
    /// of a fixed-size array does not change when a variant is added to the
    /// enum.
    pub const ALL: [RefusedCommand; 21] = [
        RefusedCommand::Stop,
        RefusedCommand::ApprovalResponse,
        RefusedCommand::Launch,
        RefusedCommand::Resume,
        RefusedCommand::Forget,
        RefusedCommand::Chat,
        RefusedCommand::Notify,
        RefusedCommand::DeployResponse,
        RefusedCommand::DeployEnroll,
        RefusedCommand::Preview,
        RefusedCommand::Compact,
        RefusedCommand::SetHarnessModel,
        RefusedCommand::RevokeDevice,
        RefusedCommand::ForgetMany,
        RefusedCommand::CancelNative,
        RefusedCommand::UsageLimits,
        RefusedCommand::DictateBegin,
        RefusedCommand::OpenApp,
        RefusedCommand::RootResponse,
        RefusedCommand::LaunchModels,
        RefusedCommand::WriteFile,
    ];

    /// The word written into the trace. The words are spelled out rather than
    /// derived, as the lifecycle marks spell out their subtypes, because they
    /// are read back from a durable trace months later and must not change
    /// when a variant is renamed.
    pub fn as_wire(&self) -> &'static str {
        match self {
            RefusedCommand::DictateBegin => "dictate_begin",
            RefusedCommand::Stop => "stop",
            RefusedCommand::ApprovalResponse => "approval_response",
            RefusedCommand::Launch => "launch",
            RefusedCommand::Resume => "resume",
            RefusedCommand::Forget => "forget",
            RefusedCommand::ForgetMany => "forget_many",
            RefusedCommand::CancelNative => "cancel_native",
            RefusedCommand::Chat => "chat",
            RefusedCommand::Notify => "notify",
            RefusedCommand::DeployResponse => "deploy_response",
            RefusedCommand::DeployEnroll => "deploy_enroll",
            RefusedCommand::Preview => "preview",
            RefusedCommand::Compact => "compact",
            RefusedCommand::SetHarnessModel => "set_harness_model",
            RefusedCommand::RevokeDevice => "revoke_device",
            RefusedCommand::UsageLimits => "usage_limits",
            RefusedCommand::LaunchModels => "launch_models",
            RefusedCommand::OpenApp => "open_app",
            RefusedCommand::RootResponse => "root_response",
            RefusedCommand::WriteFile => "write_file",
        }
    }
}

/// Why a command was refused: the classes of malformation a strict parse can
/// report, plus refusals a parse cannot detect, such as a well-formed command
/// naming a resident that does not exist.
///
/// It names the class, not the field. Naming the field would carry a string
/// the sender chose in the most important case: an unknown field in a signed
/// payload, where the field name is the sender's bytes.
///
/// These are machine words, not the sentence an operator reads. The trace
/// vocabulary decides what the phone draws for a refusal record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalReason {
    /// Without this refusal an
    /// absent field defaulted to an empty id or a false flag and was acted on.
    MissingField,
    /// A field was present with the wrong type: `"true"` or `1` where a
    /// boolean was required, a number where text was.
    WrongType,
    /// A signed payload carried a field outside its schema. Refused only in
    /// signed payloads: a field the signer wrote and the server ignored
    /// changes the meaning of what was signed.
    UnknownField,
    /// The payload named an action this server does not have, or one that
    /// does not match the action word its frame kind requires. That word
    /// equals the frame's kind for every signed kind except
    /// `deploy_response`, whose payload action is `"deploy"`. The
    /// `DeployResponse` row of [`crate::command::CommandKind::spec`] states
    /// why, and [`crate::command::CommandKind::accepts`] performs the check.
    UnknownAction,
    /// There was no body, or it was not the shape a command is at all.
    Malformed,
    /// The command was well formed and named a resident this server is not
    /// running. Not a malformation: every field is present and of the right
    /// type, and the value is wrong when checked against the activity map
    /// rather than against a schema.
    ///
    /// It exists because an unsigned `notify` stores a key for the life of an
    /// enrolment. Without a check on the name, an enrolled device could grow
    /// that registry one well-formed id at a time.
    UnknownModel,
    /// The command was signed too long ago, or carries a signing time too far
    /// in the future, to be acted on. Not a malformation either: every field
    /// parses. A signature identifies who wrote a command but not when, so
    /// without this check a payload captured once would remain a working
    /// command for as long as the key stays enrolled.
    Stale,
    /// This device has already had a command carrying this nonce carried out.
    /// The nonce log keeps each device and nonce pair for as long as a command
    /// carrying it could still be fresh, which makes a signed command
    /// single-use rather than only recent.
    Replayed,
}

impl RefusalReason {
    /// Every reason, for the same purpose and with the same compile-time pin
    /// as [`RefusedCommand::ALL`].
    pub const ALL: [RefusalReason; 8] = [
        RefusalReason::MissingField,
        RefusalReason::WrongType,
        RefusalReason::UnknownField,
        RefusalReason::UnknownAction,
        RefusalReason::Malformed,
        RefusalReason::UnknownModel,
        RefusalReason::Stale,
        RefusalReason::Replayed,
    ];

    /// The word written into the trace. See [`RefusedCommand::as_wire`].
    pub fn as_wire(&self) -> &'static str {
        match self {
            RefusalReason::MissingField => "missing_field",
            RefusalReason::WrongType => "wrong_type",
            RefusalReason::UnknownField => "unknown_field",
            RefusalReason::UnknownAction => "unknown_action",
            RefusalReason::Malformed => "malformed",
            RefusalReason::UnknownModel => "unknown_model",
            RefusalReason::Stale => "stale",
            RefusalReason::Replayed => "replayed",
        }
    }
}

/// The longest nonce a refusal carries, in characters.
pub const CARRIED_NONCE_MAX: usize = 64;

/// A refused command's nonce, if the refusal may carry it: 1 to
/// [`CARRIED_NONCE_MAX`] lowercase hex characters, which covers every nonce
/// the app mints.
///
/// Apart from the nonce, a refusal is two words from closed sets, so that none
/// of a refused frame's own bytes reach the operator. A nonce is the sender's
/// bytes, so it is carried only in a shape that can hold no text: a value
/// that is not short lowercase hex is dropped, never trimmed or escaped.
pub fn carried_nonce(nonce: &str) -> Option<String> {
    let shaped = !nonce.is_empty()
        && nonce.len() <= CARRIED_NONCE_MAX
        && nonce
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    shaped.then(|| nonce.to_string())
}
