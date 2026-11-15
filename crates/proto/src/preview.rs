//! The header that travels with a preview's open descriptor.
//!
//! `tunneld` runs as its own system user under `ProtectHome=true` and cannot
//! see the operator's home directory, which is where every resident's working
//! directory lives. So the bytes of a file the phone wants to look at can only
//! come from `tunel-cp`, and they come as a **descriptor** rather than as a
//! copy: `tunel-cp` opens the file, verifies it, and hands the open file over a
//! socket of its own with `SCM_RIGHTS`.
//!
//! **Not on `cp.sock`, for two independent reasons.** That link is one ordered
//! stream carrying, among other things, the acknowledgement of a remote stop,
//! so a 32 MiB payload written onto it would sit in front of `stop_ack` and
//! hold it there — the kill path is not made to wait on a preview. And both
//! ends read that link with buffered line readers, while `SCM_RIGHTS` delivery
//! is pinned to the exact `recvmsg` that consumes the message's bytes: a
//! buffered reader destroys that pairing, taking the descriptor's bytes into a
//! buffer where the ancillary data has already been discarded.
//!
//! Hence a second socket, one message per connection, and this header — one
//! JSON line sent in the same `sendmsg` as the descriptor it describes.
//!
//! The type lives here rather than in either daemon because it is a wire
//! format between the two, exactly as [`crate::link`] is for `cp.sock`: a
//! second definition on the receiving side would be a second thing to get
//! wrong, and the drift would be invisible until a phone saw the wrong bytes.

use serde::{Deserialize, Serialize};

/// The largest file that will be handed to a phone as a preview.
///
/// This ceiling is the **iframe's**: it is about what a phone will hold in a
/// framed document, not about what the link will carry. A preview is not a
/// frame at all — it is served as its own HTTP response, so nothing about a
/// frame's payload limit applies to it. A `read` window's ceiling is
/// `WINDOW_TARGET_BYTES` and is about a frame; they must not be reconciled.
///
/// The number itself is an **assumption, not a measurement**: nothing has
/// framed a thirty-two megabyte document on a real phone. It is set where a
/// document that large is already an unusual thing to have in a working
/// directory, so the ceiling is expected to bite rarely enough that being
/// wrong about it is cheap — but if a preview of a large PDF is ever seen to
/// fail on device, this is a guess to re-measure and not a limit to trust.
///
/// **It lives here, beside [`PreviewHeader`], because both ends need it.** It
/// began as a sender-side check, which is worth exactly as much as the sender
/// being the one that meant to send: the handoff socket is 0660 group
/// `tunel-link`, the same group that makes the updater's staging socket
/// reachable by a resident on purpose, so anything in that group can connect
/// and write a header of its own. The receiver therefore refuses a
/// [`PreviewHeader::len`] above this before a descriptor enters its store, and
/// a receiver that trusted the number would reserve and read whatever it was
/// told — from a descriptor that need not have an end. One definition, because
/// a ceiling mirrored in two crates is two ceilings as soon as one moves.
pub const PREVIEW_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// What the descriptor arriving alongside it is.
///
/// Unlike the frame payloads, the first three fields are neither optional nor
/// defaulted. This link is lenient about fields it does not know — an additive
/// one must not need a version bump on this hop, as on `cp.sock` — but each of
/// those three is load-bearing, and a header missing one describes nothing the
/// receiver can act on:
///
/// * `token` is the capability the phone redeems. Absent, the descriptor can
///   never be asked for again, and holding it is a leak with no upside.
/// * `kind` names what the descriptor is served as. The receiver holds only
///   `pdf` and refuses a header naming anything else.
/// * `len` is the **bound on the read**, not a label on it — the length that
///   was measured when the file was verified against the preview ceiling. The
///   file is free to grow afterwards (a resident writing in its own working
///   directory is the ordinary case), so a receiver that serves to end-of-file
///   enforces no ceiling at all and mislabels what it sent. It is also a
///   number the receiver must **check** rather than obey: see
///   [`PREVIEW_MAX_BYTES`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewHeader {
    pub token: String,
    /// `pdf`. A string rather than an enum so that a header naming another
    /// kind still parses and is refused by name, with a log line that says
    /// which, instead of failing as unreadable.
    pub kind: String,
    pub len: u64,
    /// The device session this token belongs to, so the receiver can hold one
    /// live token per session and retire the previous one.
    ///
    /// It rides *here*, with the descriptor, rather than on the announcement
    /// that goes to the phone over `cp.sock`, because those are two sockets
    /// with no ordering between them: a store told about the session by one
    /// and about the descriptor by the other has to be correct whichever
    /// arrives first, and this way it has one writer and one arrival to be
    /// correct about.
    ///
    /// Empty rather than absent when there is none, and defaulted rather than
    /// required, which is what makes it additive: a sender that predates the
    /// field is understood, and what it gives up is only the retirement rule.
    /// The value is the device the *session* named — never anything a phone
    /// put in a frame body, for the reason every other device-addressed answer
    /// states.
    #[serde(default)]
    pub session: String,
}

/// The file name a preview handoff socket takes when no config names one.
pub const PREVIEW_SOCKET_FILE_NAME: &str = "preview.sock";

/// Where the handoff socket lives when neither daemon was told, derived from
/// the control-plane socket both of them already know.
///
/// **This exists so a preview can be switched on without somebody at the
/// server's keyboard.** A deploy bundle allows exactly `bin/*`, `pwa/` and
/// `meta.json`, deliberately, so that a bundle can never carry a configuration
/// file and a phone can never rewrite the daemons' config by installing
/// software. The consequence is that an operator who deploys from their phone
/// receives every preview binary and can never receive the one key that turns
/// them on — and the symptom is silence, because a refused preview has no
/// shape on the wire. Making the key an override rather than a requirement is
/// what closes that, without touching what a bundle may contain.
///
/// **Derived from `cp.sock` because that is the one path both ends are
/// already required to agree on.** `tunneld` binds it as `unix_socket` and
/// `tunel-cp` dials it as `tunnel_socket`; if those two ever named different
/// files the link would already be down, loudly and for reasons that have
/// nothing to do with previews. A default derived from anywhere else would be
/// two independent guesses that agree until one moves, and the failure would
/// be the quiet one: a control plane connecting to a path nothing binds.
///
/// Its directory is also the only one that works, which is why this is a
/// derivation and not a convention: `tunneld.service` grants
/// `ReadWritePaths=` on the prefix's `state/` and nothing else, so a socket
/// elsewhere is one this daemon cannot create, and `install.sh` makes that
/// same directory traversable by group `tunel-link` so the control plane — a
/// different account — can reach the socket by name. `cp.sock` is in it
/// already, and a sibling inherits both properties for free.
///
/// It lives here, beside [`PreviewHeader`] and [`PREVIEW_MAX_BYTES`], for the
/// reason this module's own doc gives: a rule mirrored in two crates is two
/// rules the moment one of them moves.
pub fn default_socket_beside(cp_sock: &std::path::Path) -> std::path::PathBuf {
    cp_sock
        .parent()
        .unwrap_or_else(|| std::path::Path::new(""))
        .join(PREVIEW_SOCKET_FILE_NAME)
}
