use crate::frame::Frame;
use serde::{Deserialize, Serialize};

/// The protocol version of a client that predates the `v` field below.
///
/// A historical fact about the only schema that ever omitted the field, not an
/// offset from the current one: it stays 1 however far `PROTO_V` travels. It is
/// what the refusal message reports back to the operator, and a version that
/// never existed is not a number they could act on.
fn version_before_the_field() -> u16 {
    1
}

/// The plaintext greeting, and the one place the wire's version is stated.
///
/// The version rides here rather than on `Frame` because `Frame` cannot carry
/// it: `Subscribe` and `RangeRequest` have no frame at all, so a client
/// speaking a schema this server does not know would be through the boundary
/// and asking for records before anything looked.
///
/// `v` is defaulted, and that is what makes the mechanism work in both
/// directions. An internally-tagged enum ignores fields it does not know, so a
/// *new* client's greeting still parses on an *old* server; and an absent field
/// on a new server is not a parse failure but a statement — this client
/// predates the field, so it speaks version 1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Hello {
    Pair {
        #[serde(default = "version_before_the_field")]
        v: u16,
    },
    Resume {
        #[serde(default = "version_before_the_field")]
        v: u16,
    },
    /// Pairing by a short code the operator reads at the terminal, rather than
    /// by a one-time token pasted into the phone. Like `Pair` it carries only a
    /// version in the clear: the code, the signing key and the proof of
    /// possession ride inside message 3 as a [`PairRequestPayload`].
    PairRequest {
        #[serde(default = "version_before_the_field")]
        v: u16,
    },
}

impl Hello {
    /// The protocol version this client says it speaks.
    pub fn version(&self) -> u16 {
        match self {
            Hello::Pair { v } | Hello::Resume { v } | Hello::PairRequest { v } => *v,
        }
    }
}

/// Encrypted payload carried inside Noise XX message 3 (never in plaintext).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairPayload {
    pub token: String,
    pub name: String,
    pub sign_pub: String,
    /// base64 ed25519 signature over the Noise handshake hash (proof of possession)
    pub pop: String,
}

/// Encrypted payload carried inside Noise XX message 3 of a `pair_request`.
///
/// `code` is six ASCII digits. `pop` is the same proof of possession a token
/// pairing carries, over the same handshake hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequestPayload {
    pub code: String,
    pub sign_pub: String,
    pub pop: String,
}

/// Why a `pair_request` was turned away. Closed: the phone holds a sentence
/// for each word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairRefusal {
    /// No pairing session is open at the terminal.
    NoSession,
    /// The request came from an address other than the session's peer.
    WrongPeer,
    /// Another request is already waiting on this session.
    Busy,
    /// This session has taken its limit of submissions.
    Limit,
    /// The session ran out of time or was closed.
    Expired,
}

impl PairRefusal {
    /// Every word, pinned by a match with no catch-all arm in
    /// `proto/tests/wire.rs`.
    pub const ALL: [PairRefusal; 5] = [
        PairRefusal::NoSession,
        PairRefusal::WrongPeer,
        PairRefusal::Busy,
        PairRefusal::Limit,
        PairRefusal::Expired,
    ];

    /// The word on the wire, written out so a rename of a variant cannot move
    /// it.
    pub fn as_wire(&self) -> &'static str {
        match self {
            PairRefusal::NoSession => "no_session",
            PairRefusal::WrongPeer => "wrong_peer",
            PairRefusal::Busy => "busy",
            PairRefusal::Limit => "limit",
            PairRefusal::Expired => "expired",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientMsg {
    Subscribe {
        channel: String,
        after_seq: u64,
        /// How many records of history to carry, newest first; 0 means all of
        /// them. A phone opening a session wants the end of the conversation,
        /// not an overnight trace replayed record by record. Whatever is left
        /// behind is reported as a gap, never silently dropped.
        ///
        /// Defaulted, so a device that predates the field asks for everything
        /// exactly as it did before.
        #[serde(default)]
        tail: u64,
    },
    SendFrame {
        frame: Frame,
    },
    RangeRequest {
        channel: String,
        from_seq: u64,
        to_seq: u64,
        /// Where in the first record to resume. A record too large for one
        /// frame is delivered as several sharing its sequence, and a history
        /// reply is one Noise message — so a page can legitimately stop in the
        /// middle of a record, and the walk has to be able to say so.
        #[serde(default)]
        from_part: u32,
    },
    SetPushSubscription {
        subscription: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ServerMsg {
    Paired {
        device_id: String,
    },
    /// A `pair_request` was refused, with a word from [`PairRefusal`].
    PairRefused {
        reason: PairRefusal,
    },
    Frame {
        frame: Frame,
    },
    ReplayGap {
        channel: String,
        missing_from: u64,
        missing_to: u64,
    },
    History {
        channel: String,
        frames: Vec<Frame>,
    },
    /// A store-served tail for `channel` has been relayed whole: the gap
    /// marker, if there was one, and every record have gone ahead of this.
    ///
    /// Sent even when the tail carried nothing, because an empty channel's
    /// answer otherwise reaches the phone as no message at all, and silence
    /// cannot be told from a request that was lost. An app older than this
    /// drops the op unread.
    TailComplete {
        channel: String,
    },
    /// **Frozen. This shape may never change.**
    ///
    /// It is the only thing a client too old to understand this server can
    /// still read, so it is how the version refusal reaches a phone that
    /// understands nothing else here. A shipped client drops any op it does not
    /// know without a word, which means a new op invented for the refusal would
    /// be invisible to exactly the client that has to see it — and the operator
    /// would get a silently dead app instead of a sentence telling them what to
    /// do. Add fields to it and an old client ignores them; rename it, retire
    /// it, or make `message` anything but a string a human can read, and every
    /// client older than the change is beyond reach forever.
    Error {
        message: String,
    },
}
