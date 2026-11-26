//! The push kinds: the word a Web Push wake-up carries, and its typed form on
//! the internal link.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The subject of a wake-up.
///
/// This is the whole vocabulary of a third protocol, and the smallest of the
/// three. The frame envelope and the trace body vocabulary both cross the
/// WireGuard link inside a Noise session. A wake-up is sent by `tunneld` over
/// RFC 8291 to Apple's push service, and is read by `pwa/src/sw.ts` in a
/// service worker that holds none of the app's state. The sender and the
/// reader share this one definition, which `pwa/test/sw.test.ts` compares
/// against the worker's list. Without it, the two sides spelled the strings
/// separately, and tests on both sides asserted a word, `approval_pending`,
/// that nothing sends.
///
/// **This enum lists the words this build sends, not every word a `tunneld`
/// may receive.** The control plane chooses the kind and sends it to `tunneld`
/// as a [`NotifyKind`] in [`crate::link::CpToTun::Notify`]. The two binaries
/// are deployed together but may be built from different versions, so a word
/// missing here comes from a newer control plane. `tunneld` sends that word to
/// the phone unchanged (`NotifyKind::Unrecognised`). Dropping it would leave
/// the phone without a notification for a session the operator asked to
/// watch, with nothing in the app to show it was dropped. The service worker
/// shows an unknown kind as a wake-up too.
///
/// These words are not the frame kinds in [`crate::payload`].
/// `resident_exited` is spelled the same as the frame kind
/// [`crate::payload::RESIDENT_EXITED`], but each protocol defines its own
/// word, so renaming the frame kind does not rename the push kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushKind {
    /// A resident's harness ended.
    ResidentExited,
    /// A resident is blocked on the operator's answer.
    ApprovalRequested,
    /// The trace store failed to store a record. It concerns the server
    /// rather than one session, so every subscribed device is notified.
    TraceStoreFailed,
    /// A deploy card is waiting for a slide and a PIN. Sent by `tunneld`
    /// itself (`cardlink`), not the control plane, because the card never
    /// passes through the control plane. A card expires, so without this push
    /// it was seen only if the app happened to be open.
    DeployRequested,
    /// A resident asked to run a command as root and the phone must answer.
    RootRequested,
}

impl PushKind {
    /// Every kind, so the tests iterate over this list rather than one kept
    /// in step by hand. The cross-language check in `pwa/test/sw.test.ts`
    /// compares the app's list with the wire words of every kind in `ALL`,
    /// which `crates/proto/tests/constants.rs` writes to
    /// `crates/proto/tests/constants.json`.
    pub const ALL: [PushKind; 5] = [
        PushKind::ResidentExited,
        PushKind::ApprovalRequested,
        PushKind::TraceStoreFailed,
        PushKind::DeployRequested,
        PushKind::RootRequested,
    ];

    /// The word on the wire. Spelled out rather than derived by `serde` from
    /// the variant names, as the lifecycle marks and the refusal words are:
    /// an installed copy of the app that may be older than this binary reads
    /// these words, so they must not change when a variant is renamed.
    pub fn as_wire(self) -> &'static str {
        match self {
            PushKind::ResidentExited => "resident_exited",
            PushKind::ApprovalRequested => "approval_requested",
            PushKind::TraceStoreFailed => "trace_store_failed",
            PushKind::DeployRequested => "deploy_requested",
            PushKind::RootRequested => "root_requested",
        }
    }

    pub fn from_wire(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_wire() == word)
    }
}

/// The push kind carried by [`crate::link::CpToTun::Notify`], serialized as
/// the bare word.
///
/// `Unrecognised` holds a word this build's [`PushKind`] does not list, so a
/// `tunneld` older than the control plane decodes the message and sends the
/// word on unchanged. Build a value from a string with
/// [`NotifyKind::from_word`], which returns `Known` for every word `PushKind`
/// lists. Both variants are public, so `Unrecognised` built directly with a
/// listed word would serialize identically but compare unequal to `Known`, and
/// `tunneld` would log it as unknown. No code builds one that way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyKind {
    Known(PushKind),
    Unrecognised(String),
}

impl NotifyKind {
    /// The kind for a word: `Known` when [`PushKind::from_wire`] names it,
    /// `Unrecognised` otherwise.
    pub fn from_word(word: &str) -> Self {
        match PushKind::from_wire(word) {
            Some(kind) => NotifyKind::Known(kind),
            None => NotifyKind::Unrecognised(word.to_string()),
        }
    }

    /// The word on the wire, the same bytes for both variants.
    pub fn as_wire(&self) -> &str {
        match self {
            NotifyKind::Known(kind) => kind.as_wire(),
            NotifyKind::Unrecognised(word) => word,
        }
    }
}

impl From<PushKind> for NotifyKind {
    fn from(kind: PushKind) -> Self {
        NotifyKind::Known(kind)
    }
}

impl Serialize for NotifyKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_wire())
    }
}

impl<'de> Deserialize<'de> for NotifyKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let word = String::deserialize(deserializer)?;
        Ok(NotifyKind::from_word(&word))
    }
}
