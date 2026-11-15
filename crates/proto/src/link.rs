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
    /// holds for a channel, oldest-first, and the span it holds that they do
    /// not cover.
    ///
    /// Distinct from `History` all the way to the phone, and not merely a
    /// second use of it. `History` is the answer to a range request, and the
    /// app advances its gap marker by the highest sequence one carries; a
    /// tail's sequences are the newest in the channel, so an app told these
    /// were history would read them as proof that the older span had been
    /// filled and close the marker over records it has never seen.
    Tail {
        device_id: String,
        channel: String,
        frames: Vec<Frame>,
        /// The inclusive span the store holds and `frames` does not carry.
        ///
        /// Both zero when nothing older exists. A span claimed for records
        /// that were never written is a marker nothing can satisfy: the range
        /// request it invites comes back empty forever, because there is
        /// nothing on disk to answer it with.
        missing_from: u64,
        missing_to: u64,
        /// Which ask this answers: opaque to the control plane, minted by
        /// `tunneld`, and echoed unchanged from the request. `0` means
        /// uncorrelated — what an older peer on either side writes, and what
        /// `tunneld` reads as "send it the way an uncorrelated answer has
        /// always gone".
        #[serde(default)]
        ask: u64,
    },
    /// One frame for one device, delivered and never stored.
    ///
    /// `Deliver` is the wrong shape for an answer that is not part of the
    /// operator's record. It appends to the control-channel log first — a log
    /// nothing prunes, read whole into memory on the first append after every
    /// restart — and the hub then broadcasts it to every device subscribed to
    /// `control`, which is all of them. An answer carrying file contents sent
    /// that way would become a permanent second copy inside the trace store
    /// and would cross every other phone's link on the way.
    ///
    /// So this is the route `History` and `Tail` already take, generalised:
    /// `tunneld` looks the device up in `app.direct` and sends it there. It
    /// differs from them only in carrying an arbitrary frame rather than a
    /// channel's records, which is what lets a new per-device answer exist
    /// without a link variant of its own.
    Direct {
        /// Taken from the session that asked, never from a frame body — the
        /// rule [`TunToCp::TailRequest`] states, for the same reason: a body
        /// that could name the device would let one enrolled phone address
        /// another's link.
        device_id: String,
        frame: Frame,
    },
    /// A preview capability was minted for one device: the token it will put
    /// in a URL, and what the bytes behind it are.
    ///
    /// An announcement, not a mutation. The descriptor and the token reach
    /// `tunneld` on the handoff socket, which is where the store that redeems
    /// them lives; this says only that a phone should be told, and what to
    /// tell it. `tunneld` turns it into a `preview_ready` on one device's own
    /// link.
    ///
    /// It is its own variant rather than a [`Self::Direct`] carrying a frame
    /// the control plane built, so that the announcement of a capability is a
    /// shape this boundary can see: the frame is built here, on the channel
    /// this daemon chooses, out of fields that are separately named.
    PreviewMinted {
        /// Taken from the session that asked, never from a frame body — the
        /// rule [`Self::Direct`] states, and it is at its sharpest here: this
        /// is a capability, and a body that could name its own recipient would
        /// let one enrolled phone have a key to another's file delivered to
        /// its own link.
        device_id: String,
        /// The session the file belongs to, echoed so the phone can put the
        /// answer on the screen that asked.
        model_id: String,
        /// The capability itself: 32 bytes of OS randomness, hex.
        token: String,
        /// `pdf`: the only kind a preview is served as, decided by the file's
        /// own first bytes. Still a string on this link, so a line from an
        /// older control plane naming another kind parses and is refused
        /// where the frame is built, rather than dropped as unreadable.
        kind: String,
        /// The correlation token the request carried, if it carried one.
        /// A preview mints a URL rather than acknowledging a command, so a
        /// phone that sends none is answered without one rather than with an
        /// invented one.
        nonce: Option<String>,
        /// Native file provenance where this preview used an owner's verified
        /// root; absent for independent residents and older control planes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native: Option<crate::payload::NativeFileMetadata>,
    },
    /// An app is open. Sent to the one connection that asked, which is named
    /// here because the opener is the connection and not the device: a phone
    /// with Safari and the installed app open has two.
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
    /// A listener never released would relay to whatever next binds that
    /// loopback port.
    AppStopped {
        port: u16,
    },
    Notify {
        device_id: Option<String>,
        /// The session this is about, when it is about one. Carried across
        /// the wire so `tunneld` can narrow delivery to the devices that
        /// opted into *this* session rather than every subscribed device —
        /// `None` is a notification about the server itself (the trace store,
        /// the daemon), which every subscribed device still hears about.
        model_id: Option<String>,
        kind: String,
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
        /// answers; opaque to the control plane. `0` means uncorrelated.
        #[serde(default)]
        ask: u64,
    },
    /// A device subscribed to a channel and asked for its last `tail` records.
    ///
    /// Answered from the store rather than from `tunneld`'s in-memory ring.
    /// The ring holds only what this daemon has carried since it started, so a
    /// restart — which every deploy performs — leaves a quiet channel absent
    /// from it, and an absent channel replays as complete and empty: no
    /// records, and no gap saying any are missing.
    ///
    /// Not a device capability. `tunneld` constructs this from a subscribe it
    /// has already accepted, naming the device from the session, so nothing a
    /// phone sends decides whose reply this is.
    TailRequest {
        device_id: String,
        channel: String,
        after_seq: u64,
        tail: u64,
        /// Minted by `tunneld` and echoed unchanged on the `Tail` that
        /// answers; opaque to the control plane. `0` means uncorrelated.
        #[serde(default)]
        ask: u64,
    },
    /// A verified signed `open_app`, with the connection that sent it and the
    /// origin `tunneld` serves the app under. `frame` is the signed frame whole,
    /// because the control plane verifies and spends the nonce independently.
    OpenApp {
        device_id: String,
        conn: u64,
        frame: Frame,
        tunel_origin: String,
    },
    /// The phone left an app screen. Unsigned; `frame` carries a
    /// [`crate::payload::CloseApp`] body.
    CloseApp {
        device_id: String,
        conn: u64,
        frame: Frame,
    },
    /// A connection closed, so any app it was opening or holding open may be
    /// stopped once its disconnect grace passes.
    ConnectionGone {
        conn: u64,
    },
    /// `tunneld` could not relay the app on `port` (it could not bind, or the
    /// peer is not one it serves), so the control plane stops it.
    AppRelayFailed {
        port: u16,
        reason: crate::app::AppRefusal,
    },
    /// `tunneld` refused a frame at the trust boundary, and says so, so that
    /// the control plane can write the refusal into the operator's trace.
    ///
    /// The refused frame is **not** carried and is not forwarded: the boundary
    /// whose whole job is stopping a malformed command does not then hand it
    /// one hop deeper. Only a description of the refusal travels.
    ///
    /// It is a message rather than a write because `tunneld` is a system unit
    /// in a different trust domain and cannot take the control plane's
    /// registry file lock, where the obligation to write a mark is recorded.
    /// The alternative — recording only the control plane's own refusals —
    /// would drop exactly the malformed commands from the account.
    ///
    /// A sibling of [`TunToCp::Inbound`], never a widening of it. `Inbound`
    /// carries a frame a device is permitted to send; this carries the fact
    /// that one was not.
    Refused {
        /// The device whose session sent the refused frame — taken from the
        /// session, never from the frame body, for the reason the `notify` arm
        /// states: this ends up in a trace the operator reads, and a body that
        /// could name the device would let one enrolled phone author a record
        /// attributed to another.
        device_id: String,
        /// Which command was refused. A closed set, so no part of the refused
        /// frame's own text rides this message into a trace.
        command: RefusedCommand,
        /// Why it was refused. Also a closed set, and for the same reason:
        /// a parser's error string names the offending field, which on an
        /// unknown field is the sender's bytes verbatim.
        reason: RefusalReason,
        /// The session the record belongs to, when the refused frame named one
        /// the boundary could check the shape of.
        ///
        /// `None` when the frame named no session, or named one that is not a
        /// well-formed model id — a malformed `launch` has no trace to write
        /// into, and where its record lands is the control plane's decision,
        /// not something a refused frame gets to choose.
        ///
        /// **The control plane must resolve this against the registry rather
        /// than trust it.** The value originates in the frame envelope, so the
        /// boundary's shape check narrows it to a charset; it does not make it
        /// a session that exists.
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
/// plus the two unsigned kinds that mutate something. The table is the count;
/// a number written here is a second source of truth that nothing updates.
///
/// Deliberately not every kind a device may send. A kind the boundary does not
/// check cannot be refused by it, and a variant for one would be a claim that
/// nothing makes true.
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
}

impl RefusedCommand {
    /// Every command, so the two conformance generators have a list to walk
    /// rather than one to keep in step by hand — a word with no exemplar is a
    /// word the phone's table is never held against.
    ///
    /// Pinned by `the_refusal_vocabularies_are_closed_lists`
    /// (`proto/tests/vectors.rs`), whose match has no catch-all arm: a variant
    /// added here and not to this list fails that test **to compile**. The
    /// length of a fixed-size array does not move when a variant is added
    /// beside it, so asserting one would say nothing.
    pub const ALL: [RefusedCommand; 20] = [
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
    ];

    /// The word this carries into the trace. Its own method for the reason
    /// the lifecycle marks name their subtypes rather than deriving them: the
    /// words are read back out of a durable trace months later and must not
    /// move when a variant is renamed here.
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
        }
    }
}

/// Why a command was refused: the classes of malformation a strict parse can
/// report, plus the one refusal a parse cannot see — a well-formed command
/// naming a resident that does not exist.
///
/// It says the class, not the field. Naming the field would mean carrying a
/// string the sender chose in the one case that matters most — an unknown
/// field in a signed payload, where the name *is* the sender's bytes.
///
/// These are machine words, not the sentence an operator reads. What the phone
/// draws from a refusal record is the trace vocabulary's business.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalReason {
    /// A field the command requires was absent. This is the shape of today's
    /// three live defects: an absent field silently defaulted to an empty id
    /// or a false flag, and acted on.
    MissingField,
    /// A field was present carrying the wrong type — `"true"` or `1` where a
    /// boolean was required, a number where text was.
    WrongType,
    /// A signed payload carried a field outside its schema. Refused only
    /// there: a field the signer wrote and the server ignored changes the
    /// meaning of what was signed.
    UnknownField,
    /// The payload named an action this server does not have, or named one
    /// that does not match the action word its frame kind requires.
    /// That word equals the frame's kind for every signed kind but
    /// `deploy_response`, whose payload action is `"deploy"` — see the
    /// `DeployResponse` row of [`crate::command::CommandKind::spec`] for why
    /// that exception exists, and [`crate::command::CommandKind::accepts`]
    /// for where it is checked rather than assumed here.
    UnknownAction,
    /// There was no body, or it was not the shape a command is at all.
    Malformed,
    /// The command was well formed and named a resident this server is not
    /// running. Not a malformation: every field is present and of the right
    /// type, and what is wrong is the value, checked against the activity map
    /// rather than against a schema.
    ///
    /// It exists because an unsigned `notify` stores a key for the life of an
    /// enrolment, and a name nothing bounds is a registry an enrolled device
    /// can grow one well-formed id at a time.
    UnknownModel,
    /// The command was signed too long ago, or claims to have been signed too
    /// far ahead, to still be acted on. Not a malformation either: every field
    /// reads, and what is wrong is that a signature says who wrote a command
    /// and never when — so a payload captured once would otherwise be a
    /// command that works for as long as the key stays enrolled.
    Stale,
    /// This device has already had a command carrying this nonce carried out.
    /// The pair is remembered for as long as a command carrying it could still
    /// be fresh, which is what makes a signed command single-use rather than
    /// merely recent.
    Replayed,
}

impl RefusalReason {
    /// Every reason, for the purpose and with the pin [`RefusedCommand::ALL`]
    /// carries.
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

    /// The word this carries into the trace; see [`RefusedCommand::as_wire`].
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

/// A refused command's nonce, if it may travel on the refusal: 1 to
/// [`CARRIED_NONCE_MAX`] lowercase hex characters, which is every nonce the
/// app mints.
///
/// A refusal is otherwise two words from closed sets, so that none of a
/// refused frame's own bytes reach the operator. A nonce is the sender's
/// bytes, so it is let through only in a shape that can carry no text: a
/// value that is not short lowercase hex is dropped, never trimmed or
/// escaped.
pub fn carried_nonce(nonce: &str) -> Option<String> {
    let shaped = !nonce.is_empty()
        && nonce.len() <= CARRIED_NONCE_MAX
        && nonce
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    shaped.then(|| nonce.to_string())
}
