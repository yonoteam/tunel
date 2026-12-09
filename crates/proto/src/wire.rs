use crate::frame::Frame;
use serde::{Deserialize, Serialize};

/// The protocol version of a client that predates the `v` field of [`Hello`].
///
/// A fixed value for the only schema that omitted the field, not an offset
/// from the current version: it stays 1 whatever `PROTO_V` becomes. The
/// refusal message reports it to the operator, and a version that never
/// existed would give the operator nothing to act on.
fn version_before_the_field() -> u16 {
    1
}

/// The plaintext greeting, and the only place the wire's version is sent.
///
/// The version is carried here rather than on `Frame` because `Frame` cannot
/// carry it: `Subscribe` and `RangeRequest` have no frame, so a client using a
/// schema this server does not recognise would pass the boundary and request
/// records before any version check.
///
/// The field `v` is defaulted, which makes the check work in both directions.
/// An internally tagged enum ignores unknown fields, so a *new* client's
/// greeting still parses on an *old* server. On a new server an absent field
/// is not a parse failure: it means the client predates the field and speaks
/// version 1.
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
    /// by a one-time token pasted into the phone. Like `Pair`, it carries only
    /// a version in plaintext: the code, the signing key and the proof of
    /// possession are sent inside message 3 as a [`PairRequestPayload`].
    PairRequest {
        #[serde(default = "version_before_the_field")]
        v: u16,
    },
}

impl Hello {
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
    /// Base64 ed25519 signature over the Noise handshake hash (proof of
    /// possession).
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

/// Why a `pair_request` was refused. A closed set: the phone has a sentence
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
    /// This session has accepted its maximum number of submissions.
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
        /// The number of newest history records to send, or 0 for all. A
        /// phone opening a session needs the end of the conversation, not an
        /// overnight trace replayed record by record. The records not sent
        /// are reported as a gap, never dropped silently.
        ///
        /// Defaulted, so a device that predates the field receives the whole
        /// history, as before.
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
        /// The part of the first record to resume from. A record too large
        /// for one frame is delivered as several frames sharing its sequence,
        /// and a history reply is one Noise message, so a page can end in the
        /// middle of a record and the next request must name the part.
        #[serde(default)]
        from_part: u32,
        /// Chosen by the client and echoed on the [`ServerMsg::History`] that
        /// answers this request, so a late answer to an abandoned request can
        /// be told from the current one. Never used for routing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rid: Option<u64>,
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
        /// The `rid` of the [`ClientMsg::RangeRequest`] this answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rid: Option<u64>,
    },
    /// Sent after a store-served tail for `channel` has been relayed in full:
    /// the `replay_gap`, if any, and every record precede this message.
    ///
    /// Sent even when the tail was empty, because otherwise an empty
    /// channel's answer reaches the phone as no message at all, which cannot
    /// be told apart from a lost request. An app that predates this op
    /// ignores it.
    TailComplete {
        channel: String,
    },
    /// **Frozen. This shape may never change.**
    ///
    /// It is the only message a client too old for this server can still
    /// read, so it carries the version refusal to a phone that understands
    /// nothing else here. A shipped client silently drops any op it does not
    /// recognise, so a new op for the refusal would be invisible to exactly
    /// the client that must see it, and the operator would get an unresponsive
    /// app instead of a sentence saying what to do. An old client ignores
    /// added fields. Renaming or removing this variant, or making `message`
    /// anything other than human-readable text, leaves every client older than
    /// the change unable to receive the refusal.
    Error {
        message: String,
    },
}
