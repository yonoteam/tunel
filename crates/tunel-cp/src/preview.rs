//! What may be previewed, and the descriptor a preview is served from.
//!
//! The app's content-security policy refuses every in-app framing, so a PDF
//! cannot be drawn inside the shell: it has to arrive as its own HTTP
//! response. This module decides whether a file may become one at all, and
//! hands back the open descriptor it decided about.
//!
//! Three things about it are load bearing.
//!
//! **The path boundary does not move.** [`crate::browse::resolve_within`] is
//! still the single interpreter of a device-supplied path, reached here through
//! [`crate::read::resolve`], which is how a name relative to a resident's
//! working directory is turned into an absolute one. Nothing here re-implements
//! containment; a second implementation is a second thing to get wrong.
//!
//! **The containment question is asked again, of the open file.**
//! `resolve_within`'s answer is a claim about the filesystem at the moment it
//! was read, and it says so. Between the resolve and the open, the name it
//! agreed to can be replaced by a symlink to anything the operator can read —
//! and the open follows it. So the question is put a second time, to the
//! descriptor, by canonicalising `/proc/self/fd/<n>`. This is the same shape
//! the launch path uses when it re-checks containment after creating a
//! directory.
//!
//! Exactly what that answers is worth stating, because it is narrower than
//! "the descriptor was checked": `/proc/self/fd/<n>` is the descriptor's
//! current *name*, resolved by `realpath`, and not the inode's identity. It
//! closes the symlink swap, which is the window that matters — the resolve
//! agreed about one name and the open followed another. It does not decide
//! that the inode is reachable only from inside the root: a **hardlink**
//! planted in the root to a file outside it passes, and so does a **rename**
//! into the root between the open and this check. Neither is an escalation.
//! Both need write access inside the resident's own working directory, which
//! the resident already has, and a resident can put whatever bytes it likes in
//! its own directory by simply writing them.
//!
//! **Only a PDF is previewable, and the file's first bytes decide whether it
//! is one.** An extension is a claim a file makes about itself, and a
//! resident's directory is full of files a model wrote — `notreally.pdf`
//! holding a page of HTML is a file the model named, not a PDF, and it is
//! refused. A page is opened as an app instead, under that feature's own
//! confinement.
//!
//! The three steps are separate public functions and [`open_preview`] composes
//! them, because a caller cannot otherwise interpose between resolving a path
//! and opening it — and a race that cannot be expressed in a test is one that
//! gets a stand-in test that always passes. That seam is also how the window
//! could be *re-*opened, so what a route consumes is [`VerifiedPreview`], which
//! only [`verify`] can construct: a caller may still open a path itself, but it
//! cannot hand the result to anything typed against a verified preview.

use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::browse::within_root;
use crate::read::PREVIEW_MAX_BYTES;

/// What the preview will be served as. A PDF is the only kind there is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Pdf,
}

impl PreviewKind {
    /// The word this kind is spelled with on the wire.
    ///
    /// It belongs here, beside the code that decides the kind, rather than in
    /// whichever handler happens to fill the field in: a handler that decided
    /// correctly and spelled it `PDF` would agree with itself and with its own
    /// tests, and both the receiving daemon and the phone would refuse it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
        }
    }
}

/// Why a file will not be previewed.
///
/// Deliberately coarse. As in [`crate::read`], "you may not look here" and
/// "there is nothing here" are different readings of the operator's filesystem
/// and a device is told neither: everything that is absent, unreachable,
/// refused by the filesystem, or outside the root arrives as [`Self::NotFound`],
/// with the real errno going to the operator's log. The other three are facts
/// the device already knows — it asked about a name it saw in a listing, and
/// the size was in that listing too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewRefusal {
    NotFound,
    NotAFile,
    TooLarge,
    NotPreviewable,
}

/// A file that has been opened and then checked, and the only thing a route
/// may be given.
///
/// The fields are private and there is no constructor: [`verify`] is the sole
/// way to make one, and it takes the [`File`] by value, so a descriptor that
/// was never checked cannot become a `VerifiedPreview`. This is what keeps the
/// three-step seam from being a way to re-open the window it exists to test —
/// `resolve` hands back a path and `open` takes one, but nothing built that way
/// can be passed to something that wants a verified preview.
///
/// It is deliberately not `Clone` and hands the file out once: a preview is a
/// descriptor, and two owners of one file offset is not a thing to make easy.
#[derive(Debug)]
pub struct VerifiedPreview {
    file: File,
    kind: PreviewKind,
    len: u64,
}

impl VerifiedPreview {
    /// What it will be served as.
    pub fn kind(&self) -> PreviewKind {
        self.kind
    }

    /// How many bytes were verified — **a bound on the read, not a label on
    /// it**.
    ///
    /// This is the number [`crate::read::PREVIEW_MAX_BYTES`] was checked
    /// against, measured at the moment [`verify`] ran. The file can grow
    /// afterwards: a resident writing to its own working directory is the
    /// ordinary case, not an attack. A route that copies the whole descriptor
    /// and reports this as a `Content-Length` therefore enforces no ceiling at
    /// all — it sends whatever the file has become, and mislabels it.
    ///
    /// So the read must be bounded by this number, which is what
    /// [`Self::into_reader`] does; use it rather than reaching for the file and
    /// remembering to. This accessor is for the header.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the verified file is empty.
    ///
    /// Never true of a preview [`verify`] made, since a file of no bytes does
    /// not begin with a PDF's signature. Kept beside [`Self::len`] as the
    /// question about the file that it is.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes to serve: the verified descriptor, stopped at the verified
    /// length.
    ///
    /// The bound is applied here rather than left to the caller, because the
    /// ceiling is only a ceiling if something enforces it and a caller that
    /// forgets produces no error at all — just a larger response than the
    /// number beside it claims.
    pub fn into_reader(self) -> std::io::Take<File> {
        self.file.take(self.len)
    }
}

/// The bytes a PDF begins with. Four is the whole of the signature; the version
/// that follows it is not part of the question being asked here.
const PDF_MAGIC: &[u8] = b"%PDF";

/// Turns a device's path — relative to one resident's working directory — into
/// an absolute one, through the single interpreter of device-supplied paths.
///
/// The refusal is flattened to [`PreviewRefusal::NotFound`] on purpose: the
/// resolver distinguishes "outside the root", "cannot be examined" and "names
/// something other than a plain component", and each of those is a reading of
/// the operator's filesystem the device has no business getting. The whole of
/// it goes to the log instead.
pub fn resolve(root: &Path, rel: &str) -> Result<PathBuf, PreviewRefusal> {
    crate::read::resolve(root, rel).map_err(|err| {
        tracing::warn!(requested = rel, error = %err, "a device asked to preview a path it may not reach");
        PreviewRefusal::NotFound
    })
}

/// Opens a resolved path for reading.
///
/// Says nothing about what was opened — that is [`verify`]'s job, asked of the
/// descriptor rather than of the path, so that a swap between here and there
/// cannot change the answer.
///
/// Opened non-blocking because a resolved path may name a FIFO: a blocking
/// `open` of one with no writer never returns, and a device would be able to
/// wedge the thread that asked. On a regular file the flag has no effect, and a
/// FIFO is refused by [`verify`] a moment later anyway.
///
/// Symlinks are followed, as the file explorer follows them when it decides
/// what to draw: a link to a file inside the root is a file to whoever tapped
/// its name. Where it points is the question [`verify`] asks.
pub fn open(p: &Path) -> Result<File, PreviewRefusal> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(p)
        .map_err(|err| {
            tracing::warn!(path = %p.display(), error = %err, "a file to preview could not be opened");
            PreviewRefusal::NotFound
        })
}

/// Decides what an open descriptor may be previewed as, and how long it is.
///
/// Takes the [`File`] **by value** and gives back a [`VerifiedPreview`]: the
/// descriptor a route serves is the one this function checked, because there is
/// no other way to obtain the type a route accepts.
///
/// Every question is asked of the descriptor: containment by canonicalising
/// `/proc/self/fd/<n>`, the file type and the length by `fstat`, the kind by
/// the first bytes read positionally. Nothing is read from a path a second
/// time, so nothing that happens to the path after [`open`] can change what
/// this answers about the file that will actually be served.
///
/// The head is read with `read_at`, which does not move the file offset: the
/// descriptor handed back is still at the beginning of the file for whoever
/// serves it.
pub fn verify(f: File, root: &Path) -> Result<VerifiedPreview, PreviewRefusal> {
    let md = verify_contained_file(&f, root)?;
    let len = md.len();
    if len > PREVIEW_MAX_BYTES {
        return Err(PreviewRefusal::TooLarge);
    }

    let head = read_head(&f).map_err(|err| {
        tracing::warn!(error = %err, "the head of a preview could not be read");
        // A file whose first bytes cannot be read has not said what it is, and
        // this is the one place a kind is decided.
        PreviewRefusal::NotPreviewable
    })?;
    // Anything that does not begin as a PDF is refused, an empty file
    // included: the name is a claim the file makes about itself.
    if !head.starts_with(PDF_MAGIC) {
        return Err(PreviewRefusal::NotPreviewable);
    }
    Ok(VerifiedPreview {
        file: f,
        kind: PreviewKind::Pdf,
        len,
    })
}

/// Asks an open descriptor whether it is a regular file inside `root`, and
/// returns its `fstat`.
///
/// Containment is decided by canonicalising `/proc/self/fd/<n>`, the name the
/// kernel gives the open file, not the name that was asked about, so a symlink
/// swapped in between a resolve and the open is refused here. The type comes
/// from `fstat` on the same descriptor. Shared with the static app server,
/// which serves files under the same rule.
pub fn verify_contained_file(f: &File, root: &Path) -> Result<std::fs::Metadata, PreviewRefusal> {
    // The name the kernel gives the open file, not the name the device asked
    // about. A `(deleted)` link — the file unlinked since it was opened —
    // fails to canonicalise, and is refused here with everything else that
    // cannot be resolved.
    let actual =
        std::fs::canonicalize(format!("/proc/self/fd/{}", f.as_raw_fd())).map_err(|err| {
            tracing::warn!(error = %err, "an opened file could not be resolved back to a path");
            PreviewRefusal::NotFound
        })?;
    if let Err(err) = within_root(root, &actual) {
        // The whole of it — the resolved target included — goes to the log,
        // where an operator sees it; the device hears that there is nothing it
        // can reach. Reaching this means the name changed under the resolve.
        tracing::warn!(error = %err, "an opened file resolved outside its root");
        return Err(PreviewRefusal::NotFound);
    }

    let md = f.metadata().map_err(|err| {
        tracing::warn!(error = %err, "an opened file could not be examined");
        PreviewRefusal::NotFound
    })?;
    // A directory, a socket, a FIFO or a device node is not a document, and
    // reading one is not always even bounded.
    if !md.is_file() {
        return Err(PreviewRefusal::NotAFile);
    }
    Ok(md)
}

/// Resolves, opens and verifies, in that order.
///
/// The caller gets the descriptor that was verified — not a path to open again,
/// which would reopen the question this module exists to settle.
pub fn open_preview(root: &Path, rel: &str) -> Result<VerifiedPreview, PreviewRefusal> {
    let path = resolve(root, rel)?;
    let file = open(&path)?;
    verify(file, root)
}

/// The file's first bytes, positionally, without moving its offset.
///
/// A single `read` may return less than it was asked for, and a short read here
/// would look like a file too small to carry a signature.
fn read_head(f: &File) -> std::io::Result<Vec<u8>> {
    let mut buf = [0u8; PDF_MAGIC.len()];
    let mut filled = 0;
    while filled < buf.len() {
        match f.read_at(&mut buf[filled..], filled as u64)? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(buf[..filled].to_vec())
}

// --------------------------------------------------- handing it to tunneld

/// The header that travels with the descriptor. Defined in `proto` because it
/// is a wire format between two daemons, and re-exported here so the sending
/// side reads as one thing.
pub use proto::preview::PreviewHeader;

/// Sends one header and one open descriptor in a single `sendmsg`, then
/// closes.
///
/// **Test-only, and gated so that it is.** `tunneld` accepts whatever crosses
/// this socket, bounding its read by the `len` the header names and asking no
/// question about the path the descriptor came from — every check that decides
/// whether a file may be previewed at all happens on this side, against the
/// open descriptor, and is what [`VerifiedPreview`] exists to be the evidence
/// of. A production caller reaching a raw `PreviewHeader` past that evidence
/// would be typing the wire against nothing: it could name a length the file
/// was never measured at, or send a descriptor for a path that was never
/// resolved. So the only unconditional route to this socket is
/// [`hand_over`], which takes a [`VerifiedPreview`] and builds the header out
/// of it; this and [`send_header_and_fd`] are compiled only under the
/// `testing` feature, which the production `tunel-cp` and `tunel-resident`
/// binaries do not enable and `tunneld`'s dev-dependency does.
///
/// `tunneld` cannot open a resident's file at all — it runs as its own system
/// user under `ProtectHome=true`, and the operator's home directory, where
/// every resident's working directory lives, is not in its filesystem view.
/// So the bytes reach it as the open file itself.
///
/// **One `sendmsg`, on a socket of its own.** `SCM_RIGHTS` delivery is pinned
/// to the single `recvmsg` that consumes the message's bytes, and both ends of
/// `cp.sock` read it through buffered line readers, which destroys that
/// pairing. Copying the bytes over `cp.sock` instead is worse: that link is one
/// ordered stream, so a 32 MiB payload would sit in front of the `stop_ack`
/// behind it, and the kill path is not made to wait on a preview.
#[cfg(feature = "testing")]
pub fn send_preview_fd(sock: &Path, header: &PreviewHeader, file: File) -> std::io::Result<()> {
    send_header(sock, header, file)
}

/// The transport underneath [`hand_over`]: one `sendmsg` carrying `header`
/// exactly as given, plus `file`.
///
/// Test-only for the reason [`send_preview_fd`] gives, and more sharply — this
/// one takes the header as bytes, so it can send anything at all. The
/// receiving side's tests need exactly that: they drive it with headers a
/// correct sender would never write. A second `SCM_RIGHTS` send living in a
/// test would be the one thing this socket exists to get right, written
/// twice — and the copy in the test would be the one nothing checks.
#[cfg(feature = "testing")]
pub fn send_header_and_fd(sock: &Path, header: &[u8], file: File) -> std::io::Result<()> {
    send_bytes_and_fd(sock, header, file)
}

/// One JSON line for `header`, sent with `file`.
///
/// The line ending is not decoration: the receiver deserializes the bytes one
/// `recvmsg` returned, and a sender that wrote none would still be understood,
/// but every reader of this socket then has to know that. It is written here,
/// once, on the honest path.
fn send_header(sock: &Path, header: &PreviewHeader, file: File) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(header)?;
    line.push(b'\n');
    send_bytes_and_fd(sock, &line, file)
}

/// The `sendmsg` itself.
///
/// The header and the descriptor go in the same call because ancillary data is
/// delivered with the first byte of the message it rides. Taking `file` by
/// value closes this side's copy on return: the receiver's descriptor refers to
/// the same open file, and nothing here needs a second owner of that offset.
///
/// A partial write is reported rather than left to the receiver to parse. The
/// header is a few dozen bytes into an empty socket buffer, so it does not
/// happen; if it ever did, the descriptor would arrive beside a truncated JSON
/// line, and a receiver reading that as a header would be reading whatever the
/// truncation happened to leave valid. `EINTR` is retried rather than reported:
/// on a stream socket it means a signal arrived before anything was sent, so
/// nothing has been half-delivered and the alternative is losing a handoff to
/// a signal that had nothing to do with it.
fn send_bytes_and_fd(sock: &Path, header: &[u8], file: File) -> std::io::Result<()> {
    use std::os::unix::net::UnixStream;

    let stream = UnixStream::connect(sock)?;
    let fd = file.as_raw_fd();

    let mut cmsg = OneFdCmsg([0u8; ONE_FD_CMSG_BYTES]);
    let control_len = one_fd_cmsg_space()?;

    let mut iov = libc::iovec {
        iov_base: header.as_ptr() as *mut libc::c_void,
        iov_len: header.len(),
    };
    // SAFETY: `msghdr` is a plain C struct with padding the kernel reads;
    // zeroing it is how it is initialised, and every field this call depends
    // on is assigned immediately below.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg.0.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = control_len as _;

    // SAFETY: `msg.msg_control` points at `cmsg`, which is alive for the whole
    // of this function and is aligned for `cmsghdr`; `one_fd_cmsg_space` has
    // established that one descriptor's control message fits in it, so
    // `CMSG_FIRSTHDR` addresses memory inside the buffer and `CMSG_DATA` a
    // descriptor's worth after its header.
    unsafe {
        let hdr = libc::CMSG_FIRSTHDR(&msg);
        if hdr.is_null() {
            return Err(std::io::Error::other(
                "no room for a descriptor's control message",
            ));
        }
        (*hdr).cmsg_level = libc::SOL_SOCKET;
        (*hdr).cmsg_type = libc::SCM_RIGHTS;
        (*hdr).cmsg_len = libc::CMSG_LEN(SIZE_OF_FD as libc::c_uint) as _;
        std::ptr::copy_nonoverlapping(
            std::ptr::addr_of!(fd).cast::<u8>(),
            libc::CMSG_DATA(hdr),
            SIZE_OF_FD,
        );
    }

    let sent = loop {
        // SAFETY: `stream` owns the socket for the whole of this call, and
        // `msg` points at an iovec, a header slice and a control buffer that
        // all outlive it.
        let n = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, 0) };
        if n >= 0 {
            break n as usize;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    };
    // `fd` was read out of `file` and handed to the kernel by number; the file
    // has to still be open at the moment `sendmsg` runs, so it is dropped
    // deliberately here rather than left to the end of a scope somebody may
    // later shorten.
    drop(file);

    if sent != header.len() {
        return Err(std::io::Error::other(format!(
            "a preview header was sent short: {sent} of {} bytes",
            header.len()
        )));
    }
    Ok(())
}

/// The size of one file descriptor as the kernel passes it in an `SCM_RIGHTS`
/// payload.
const SIZE_OF_FD: usize = std::mem::size_of::<libc::c_int>();

/// The fixed ancillary buffer's size. `CMSG_SPACE(sizeof(int))` is 24 on
/// 64-bit Linux, so this is comfortably above it; [`one_fd_cmsg_space`]
/// refuses rather than overflowing if that ever stops being true.
const ONE_FD_CMSG_BYTES: usize = 64;

/// Ancillary space for exactly one descriptor, aligned for `struct cmsghdr`.
///
/// A bare `[u8; N]` is aligned to one byte, and `CMSG_FIRSTHDR` hands back a
/// pointer into it that is then written through as a `cmsghdr` — on a
/// misaligned buffer that is undefined behaviour rather than a wrong answer,
/// which is why the alignment is stated here rather than hoped for.
#[repr(C, align(8))]
struct OneFdCmsg([u8; ONE_FD_CMSG_BYTES]);

const _: () = assert!(std::mem::align_of::<libc::cmsghdr>() <= 8);

/// `CMSG_SPACE(sizeof(int))`, refused rather than truncated if it does not fit
/// the fixed buffer.
fn one_fd_cmsg_space() -> std::io::Result<usize> {
    // SAFETY: `CMSG_SPACE` is const arithmetic over its argument — it reads no
    // memory and dereferences nothing. It is `unsafe` only because libc emits
    // the whole `CMSG_*` family that way, most of which does take pointers.
    let space = unsafe { libc::CMSG_SPACE(SIZE_OF_FD as libc::c_uint) } as usize;
    if space > ONE_FD_CMSG_BYTES {
        return Err(std::io::Error::other(
            "ancillary space for one descriptor does not fit the fixed buffer",
        ));
    }
    Ok(space)
}

/// Hands a verified preview to `tunneld`, to be redeemed under `token` by the
/// device `session` names.
///
/// **The only route to that socket a production build has.** It is in this
/// module because it reads the private file out of a [`VerifiedPreview`], and
/// there is deliberately **no public accessor for the raw descriptor**: the
/// ceiling a verified preview carries is only a ceiling if nothing can take the
/// file out from under it, and `into_reader` — which applies the bound — is
/// otherwise the only way to the bytes. The raw senders beside it are compiled
/// only under the `testing` feature, so nothing outside a test can put a header
/// on this wire that no verification stands behind.
///
/// What crosses the socket is the verified descriptor and the verified length,
/// never the path: reopening the name would reopen the symlink window that
/// checking the descriptor closed. The length in the header is the one measured
/// at verification, not a fresh `fstat`, and the receiver bounds its read by
/// it — the file may grow afterwards, and a resident writing to its own working
/// directory is the ordinary case.
///
/// `session` is the device the tunnel authenticated, taken from the inbound
/// message and never from the frame body. It is what makes the receiver's "one
/// live token per session" rule mean the phone that asked, and it rides this
/// socket rather than the announcement because the two have no ordering
/// between them.
pub fn hand_over(
    sock: &Path,
    session: &str,
    token: &str,
    preview: VerifiedPreview,
) -> std::io::Result<()> {
    let header = PreviewHeader {
        token: token.to_string(),
        kind: preview.kind.as_str().to_string(),
        len: preview.len,
        session: session.to_string(),
    };
    send_header(sock, &header, preview.file)
}
