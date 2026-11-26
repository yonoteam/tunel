//! The header sent with a preview's open file descriptor.
//!
//! `tunneld` runs as its own system user under `ProtectHome=true` and cannot
//! read the operator's home directory, where every resident's working
//! directory is. So the bytes of a file the phone previews can only come from
//! `tunel-cp`, and they come as a **descriptor** rather than a copy:
//! `tunel-cp` opens the file, verifies it, and passes the open file over a
//! separate socket with `SCM_RIGHTS`.
//!
//! **Not on `cp.sock`, for two independent reasons.** That link is one ordered
//! stream that also carries the acknowledgement of a remote stop, so a 32 MiB
//! payload written onto it would delay `stop_ack` behind it, and the kill path
//! must not wait for a preview. And both ends read that link with buffered
//! line readers, while `SCM_RIGHTS` delivery is tied to the exact `recvmsg`
//! that consumes the message's bytes. A buffered reader breaks that pairing:
//! it reads the message's bytes into a buffer after the ancillary data has
//! been discarded.
//!
//! Hence a second socket, one message per connection, and this header: one
//! JSON line sent in the same `sendmsg` as the descriptor it describes.
//!
//! The type is defined here rather than in either daemon because it is a wire
//! format between the two, as [`crate::link`] is for `cp.sock`. A second
//! definition on the receiving side could drift, and the drift would go
//! unnoticed until a phone received the wrong bytes.

use serde::{Deserialize, Serialize};

/// The largest file served to a phone as a preview.
///
/// This ceiling is about what a phone can hold in an **iframe**, not about
/// what the link carries. A preview is not a frame: it is served as its own
/// HTTP response, so a frame's payload limit does not apply to it. A `read`
/// window's ceiling is `WINDOW_TARGET_BYTES` and limits a frame. The two
/// limits are independent and must not be made equal.
///
/// The value is an **assumption, not a measurement**: no 32 MiB document has
/// been framed on a real phone. It is set where a document that large is
/// already unusual in a working directory, so the ceiling is rarely reached
/// and an error in it costs little. If a preview of a large PDF fails on a
/// device, re-measure this value rather than trust it.
///
/// **It is defined here, beside [`PreviewHeader`], because both ends check
/// it.** A check on the sender alone assumes the intended sender wrote the
/// header. The handoff socket is 0660 group `tunel-link`, the group that
/// deliberately makes the updater's staging socket reachable by a resident,
/// so any process in that group can connect and write its own header. The
/// receiver therefore refuses a [`PreviewHeader::len`] above this before a
/// descriptor enters its store. A receiver that trusted the number would
/// reserve and read whatever length it was given, from a descriptor that may
/// have no end. One definition, because a ceiling copied into two crates
/// diverges as soon as one copy changes.
pub const PREVIEW_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// Describes the descriptor sent in the same message.
///
/// Unlike the frame payloads, the first three fields are neither optional nor
/// defaulted. This link ignores fields it does not recognise, so an added
/// field needs no version bump on this hop, as on `cp.sock`. But the receiver
/// cannot act on a header missing any of these three:
///
/// * `token` is the capability the phone redeems. Without it the descriptor
///   can never be requested, and holding it open only leaks it.
/// * `kind` names what the descriptor is served as. The receiver accepts only
///   `pdf` and refuses a header naming anything else.
/// * `len` is the **bound on the read**, not a label: the length measured when
///   the file was verified against the preview ceiling. The file may grow
///   afterwards (a resident writing in its own working directory is the
///   ordinary case), so a receiver that served to end of file would enforce
///   no ceiling and mislabel what it sent. The receiver must also **check**
///   the value rather than trust it: see [`PREVIEW_MAX_BYTES`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewHeader {
    pub token: String,
    /// The preview kind is always `pdf`. A string rather than an enum so that a header naming
    /// another kind still parses and is refused with a log line naming the
    /// kind, instead of failing as unreadable.
    pub kind: String,
    pub len: u64,
    /// The device session this token belongs to, so the receiver can keep
    /// one live token per session and retire the previous one.
    ///
    /// It is sent *here*, with the descriptor, rather than on the
    /// announcement sent over `cp.sock`, because the two sockets have no
    /// ordering between them. A store that learned the session from one
    /// socket and the descriptor from the other would have to be correct in
    /// either arrival order. Sent here, both arrive in one message from one
    /// writer.
    ///
    /// Empty when there is no session, and defaulted rather than required,
    /// so a sender that predates the field still parses. Such a sender loses
    /// only the retirement rule. The value is the device the *session* named,
    /// never a value a phone put in a frame body, for the reason every other
    /// device-addressed answer states.
    #[serde(default)]
    pub session: String,
}

/// The file name of the preview handoff socket when no config names one.
pub const PREVIEW_SOCKET_FILE_NAME: &str = "preview.sock";

/// The handoff socket path when neither config names one: the sibling of
/// the control-plane socket both daemons are configured with.
///
/// **This lets a server whose daemons were updated from a phone serve
/// previews.** A deploy bundle may contain only `bin/*`, `pwa/` and
/// `meta.json`, deliberately, so that installing software from a phone can
/// never rewrite the daemons' config. An operator who deploys from a phone
/// therefore receives every preview binary but never a new config key. If the
/// key were required, previews would fail with no reason shown, because a
/// refused preview is answered with a bare `request_refused`. Making the key
/// an override rather than a requirement removes that failure without
/// changing what a bundle may contain.
///
/// **Derived from `cp.sock` because both daemons must already agree on that
/// path.** `tunneld` binds it as `unix_socket` and `tunel-cp` dials it as
/// `tunnel_socket`. If those named different files, the link would already be
/// down with errors unrelated to previews. A default derived from any other
/// path would be two independent choices that agree until one changes, and
/// the failure would be silent: a control plane connecting to a path nothing
/// binds.
///
/// Its directory is also the only one that works: `tunneld.service` grants
/// `ReadWritePaths=` on the prefix's `state/` and nowhere else, so `tunneld`
/// cannot create a socket elsewhere, and `install.sh` makes that directory
/// traversable by group `tunel-link` so the control plane, a different
/// account, can reach the socket by name. `cp.sock` is already in that
/// directory, so its sibling has both properties.
///
/// It is defined here, beside [`PreviewHeader`] and [`PREVIEW_MAX_BYTES`], so
/// that both daemons use one definition, for the reason the module
/// documentation gives.
pub fn default_socket_beside(cp_sock: &std::path::Path) -> std::path::PathBuf {
    cp_sock
        .parent()
        .unwrap_or_else(|| std::path::Path::new(""))
        .join(PREVIEW_SOCKET_FILE_NAME)
}
