//! Decides whether a file may be previewed, and returns the open descriptor
//! the preview is served from.
//!
//! The app's content-security policy refuses every in-app framing, so a PDF
//! cannot be drawn inside the shell and is served as its own HTTP response.
//! This module decides whether a file may be served that way, and returns the
//! open descriptor it checked.
//!
//! Three properties are load-bearing.
//!
//! **Containment has one implementation.** [`crate::browse::resolve_within`]
//! is the single interpreter of a device-supplied path, reached here through
//! [`crate::read::resolve`], which turns a name relative to a resident's
//! working directory into an absolute path. Nothing here re-implements
//! containment, because a second implementation could disagree with the
//! first.
//!
//! **Containment is checked again on the open file.** `resolve_within`
//! describes the filesystem at the moment it read it. Between the resolve and
//! the open, the name it accepted can be replaced by a symlink to any file the
//! operator can read, and the open follows it. So the check is repeated on the
//! descriptor, by canonicalising `/proc/self/fd/<n>`. The launch path likewise
//! re-checks containment after creating a directory.
//!
//! That check is narrower than "the descriptor was checked":
//! `/proc/self/fd/<n>` is the descriptor's current *name*, resolved by
//! `realpath`, not the inode's identity. It refuses the symlink swap, where the
//! resolve accepted one name and the open followed another. It does not prove
//! that the inode is reachable only from inside the root: a **hardlink** in the
//! root to a file outside it passes, and so does a **rename** into the root
//! between the open and the check. Neither grants new access. Both need write
//! access inside the resident's own working directory, and with that access a
//! resident can write any bytes there directly.
//!
//! **Only a PDF is previewable, and the file's first bytes decide whether it
//! is one.** The extension is only part of the name, and a resident's
//! directory holds files a model wrote and named: `notreally.pdf` holding a
//! page of HTML is not a PDF and is refused. A page is opened as an app
//! instead, under that feature's confinement.
//!
//! The three steps are separate public functions composed by
//! [`open_preview`], so a test can interpose between resolving a path and
//! opening it. Without that seam the race could not be tested, and a test
//! standing in for it would always pass. The same seam would let a caller
//! skip the check, so a route accepts only [`VerifiedPreview`], which only
//! [`verify`] constructs: a caller may open a path itself, but cannot pass the
//! result where a verified preview is required.

use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::browse::within_root;
use crate::read::PREVIEW_MAX_BYTES;

/// The served type of a preview. A PDF is the only kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Pdf,
}

impl PreviewKind {
    /// The kind's wire word.
    ///
    /// Defined beside the code that decides the kind, not in a handler that
    /// fills the field: a handler that spelled it `PDF` would pass its own
    /// tests, and both the receiving daemon and the phone would refuse it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
        }
    }
}

/// Why a file will not be previewed.
///
/// Deliberately coarse. As in [`crate::read`], the device is not told whether
/// a path is forbidden or absent, since either answer describes the operator's
/// filesystem: a path that is absent, unreachable, refused by the filesystem
/// or outside the root is [`Self::NotFound`], and the real errno goes to the
/// operator's log. The device already has the facts the other three report:
/// it asked about a name from a listing, and the listing carried the size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewRefusal {
    NotFound,
    NotAFile,
    TooLarge,
    NotPreviewable,
}

/// A file that has been opened and then checked, the only type a route
/// accepts.
///
/// The fields are private and there is no constructor: only [`verify`] makes
/// one, and it takes the [`File`] by value, so an unchecked descriptor cannot
/// become a `VerifiedPreview`. The three-step seam therefore cannot be used to
/// bypass the check: `resolve` returns a path and `open` takes one, but
/// nothing built that way can be passed where a verified preview is required.
///
/// Deliberately not `Clone`, and the file is handed out once: two owners of
/// one descriptor would share one file offset.
#[derive(Debug)]
pub struct VerifiedPreview {
    file: File,
    kind: PreviewKind,
    len: u64,
}

impl VerifiedPreview {
    pub fn kind(&self) -> PreviewKind {
        self.kind
    }

    /// The number of bytes verified, **a bound on the read and not only a
    /// label**.
    ///
    /// The length compared with [`crate::read::PREVIEW_MAX_BYTES`] when
    /// [`verify`] ran. The file can grow afterwards, ordinarily because the
    /// resident is still writing to it. A route that copies the whole
    /// descriptor and reports this as `Content-Length` enforces no limit: it
    /// sends the file's current contents under a wrong length.
    ///
    /// The read must therefore stop at this number, which
    /// [`Self::into_reader`] does. This accessor is for the header.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// The result is never true of a preview [`verify`] made, since an empty
    /// file does not begin with a PDF's signature. Present beside [`Self::len`]
    /// because Clippy's `len_without_is_empty` lint, warn by default and an
    /// error under the gate's `-D warnings`, flags a public `len` without it.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes to serve: the verified descriptor, limited to the verified
    /// length.
    ///
    /// The limit is applied here rather than left to the caller, because a
    /// caller that omitted it would raise no error and would send a response
    /// longer than its stated length.
    pub fn into_reader(self) -> std::io::Take<File> {
        self.file.take(self.len)
    }
}

/// The bytes a PDF begins with. The version number after them is not
/// checked.
const PDF_MAGIC: &[u8] = b"%PDF";

/// Turns a device's path, relative to one resident's working directory, into
/// an absolute one through the single interpreter of device-supplied paths.
///
/// Every refusal becomes [`PreviewRefusal::NotFound`] on purpose: the resolver
/// distinguishes "outside the root", "cannot be examined" and "names something
/// other than a plain component", and each describes the operator's filesystem
/// to the device. The full error goes to the log instead.
pub fn resolve(root: &Path, rel: &str) -> Result<PathBuf, PreviewRefusal> {
    crate::read::resolve(root, rel).map_err(|err| {
        tracing::warn!(requested = rel, error = %err, "a device asked to preview a path it may not reach");
        PreviewRefusal::NotFound
    })
}

/// Opens a resolved path for reading, with no check of what was opened.
/// [`verify`] checks the descriptor rather than the path, so a swap between
/// the two calls cannot change its result.
///
/// Opened non-blocking because a resolved path may name a FIFO: a blocking
/// `open` of a FIFO with no writer never returns, so a device could block the
/// requesting thread indefinitely. On a regular file the flag has no effect,
/// and [`verify`] refuses a FIFO.
///
/// Symlinks are followed, as the file explorer follows them when it lists a
/// directory: a link to a file inside the root is listed as that file.
/// [`verify`] checks where the link points.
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

/// Decides what an open descriptor may be previewed as, and records its
/// length.
///
/// Takes the [`File`] **by value** and returns a [`VerifiedPreview`], so the
/// descriptor a route serves is the one this function checked: no other code
/// can construct the type a route accepts.
///
/// Every check uses the descriptor: containment by canonicalising
/// `/proc/self/fd/<n>`, the file type and the length by `fstat`, the kind by
/// the first bytes read positionally. No path is read a second time, so a
/// change to the path after [`open`] cannot change the result for the file
/// that is served.
///
/// The head is read with `read_at`, which does not move the file offset, so
/// the returned descriptor is still at the start of the file.
pub fn verify(f: File, root: &Path) -> Result<VerifiedPreview, PreviewRefusal> {
    let md = verify_contained_file(&f, root)?;
    let len = md.len();
    if len > PREVIEW_MAX_BYTES {
        return Err(PreviewRefusal::TooLarge);
    }

    let head = read_head(&f).map_err(|err| {
        tracing::warn!(error = %err, "the head of a preview could not be read");
        // The kind is decided only here, from the first bytes, so a file
        // whose first bytes cannot be read has no kind.
        PreviewRefusal::NotPreviewable
    })?;
    // A file that does not begin with the PDF signature is refused whatever
    // its name, an empty file included.
    if !head.starts_with(PDF_MAGIC) {
        return Err(PreviewRefusal::NotPreviewable);
    }
    Ok(VerifiedPreview {
        file: f,
        kind: PreviewKind::Pdf,
        len,
    })
}

/// Checks that an open descriptor is a regular file inside `root`, and
/// returns its `fstat`.
///
/// Containment is decided by canonicalising `/proc/self/fd/<n>`, the kernel's
/// name for the open file rather than the requested name, so a symlink swapped
/// in between a resolve and the open is refused here. The type comes from
/// `fstat` on the same descriptor. The static app server uses this function
/// for the files it serves.
pub fn verify_contained_file(f: &File, root: &Path) -> Result<std::fs::Metadata, PreviewRefusal> {
    // A `(deleted)` link (the file unlinked since it was opened) fails to
    // canonicalise, and is refused with every other name that cannot be
    // resolved.
    let actual =
        std::fs::canonicalize(format!("/proc/self/fd/{}", f.as_raw_fd())).map_err(|err| {
            tracing::warn!(error = %err, "an opened file could not be resolved back to a path");
            PreviewRefusal::NotFound
        })?;
    if let Err(err) = within_root(root, &actual) {
        // The full error, resolved target included, goes to the operator's
        // log, and the device receives `NotFound`. This branch runs only when
        // the name changed between the resolve and the open.
        tracing::warn!(error = %err, "an opened file resolved outside its root");
        return Err(PreviewRefusal::NotFound);
    }

    let md = f.metadata().map_err(|err| {
        tracing::warn!(error = %err, "an opened file could not be examined");
        PreviewRefusal::NotFound
    })?;
    // A directory, a socket, a FIFO or a device node is not a document, and
    // a read from some of them never reaches an end.
    if !md.is_file() {
        return Err(PreviewRefusal::NotAFile);
    }
    Ok(md)
}

/// Resolves, opens and verifies, in that order.
///
/// The caller receives the verified descriptor, not a path: opening the path
/// again would reintroduce the symlink swap that verification excluded.
pub fn open_preview(root: &Path, rel: &str) -> Result<VerifiedPreview, PreviewRefusal> {
    let path = resolve(root, rel)?;
    let file = open(&path)?;
    verify(file, root)
}

/// The file's first bytes, read positionally without moving its offset.
///
/// A single `read` may return fewer bytes than requested, and a short read here
/// would look like a file too small to carry a signature, so the loop reads
/// until the buffer is full or the file ends.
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

/// The header sent with the descriptor. Defined in `proto` because it is a
/// wire format between two daemons, and re-exported here for the senders in
/// this module.
pub use proto::preview::PreviewHeader;

/// Sends one header and one open descriptor in a single `sendmsg`, then
/// closes the connection.
///
/// **Compiled only for tests.** `tunneld` accepts whatever arrives on this
/// socket, bounds its read by the header's `len`, and checks nothing about the
/// descriptor's path. Every check that decides whether a file may be
/// previewed runs on this side, against the open descriptor, and a
/// [`VerifiedPreview`] is the proof that it ran. A production caller building
/// a raw `PreviewHeader` could name a length the file was never measured at,
/// or send a descriptor for a path that was never resolved. So the only
/// unconditional route to this socket is [`hand_over`], which takes a
/// [`VerifiedPreview`] and builds the header from it. This function and
/// [`send_header_and_fd`] are compiled only under the `testing` feature, which
/// the production `tunel-cp` and `tunel-resident` binaries do not enable and
/// `tunneld`'s dev-dependency does.
///
/// `tunneld` cannot open a resident's file: it runs as its own system user
/// under `ProtectHome=true`, and the operator's home directory, which holds
/// every resident's working directory, is hidden from it. So it receives the
/// open file instead.
///
/// **One `sendmsg`, on a separate socket.** `SCM_RIGHTS` data is delivered
/// only with the `recvmsg` that consumes the message's bytes, and both ends of
/// `cp.sock` read it through buffered line readers, which would discard the
/// descriptor. Copying the bytes over `cp.sock` is also ruled out: that link is
/// one ordered stream, so a 32 MiB payload would delay any `stop_ack` queued
/// behind it, and the kill path must not wait on a preview.
#[cfg(feature = "testing")]
pub fn send_preview_fd(sock: &Path, header: &PreviewHeader, file: File) -> std::io::Result<()> {
    send_header(sock, header, file)
}

/// The transport under [`hand_over`]: one `sendmsg` carrying `header`
/// unchanged, plus `file`.
///
/// Test-only for the reason [`send_preview_fd`] gives, and more so, because it
/// takes the header as raw bytes and can send anything. The receiving side's
/// tests need that: they send headers a correct sender never writes. A
/// separate `SCM_RIGHTS` sender written in a test would duplicate the
/// socket's most delicate code, and that copy would be untested.
#[cfg(feature = "testing")]
pub fn send_header_and_fd(sock: &Path, header: &[u8], file: File) -> std::io::Result<()> {
    send_bytes_and_fd(sock, header, file)
}

/// One JSON line for `header`, sent with `file`.
///
/// The receiver deserializes the bytes of one `recvmsg` and would accept a
/// header without the trailing newline. The newline is written anyway, in
/// this one function on the production path, so the message keeps the
/// line-delimited JSON form readers of this socket expect.
fn send_header(sock: &Path, header: &PreviewHeader, file: File) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(header)?;
    line.push(b'\n');
    send_bytes_and_fd(sock, &line, file)
}

/// Performs the `sendmsg`.
///
/// The header and the descriptor go in the same call because ancillary data is
/// delivered with the first byte of the message that carries it. Taking `file`
/// by value closes this side's copy on return: the receiver's descriptor
/// refers to the same open file, and a second owner here would share its
/// offset.
///
/// A partial write is returned as an error rather than left to the receiver.
/// The header is a few dozen bytes written into an empty socket buffer, so a
/// partial write is not expected. If one occurred, the descriptor would arrive
/// beside a truncated JSON line that the receiver might parse as a different
/// valid header. `EINTR` is retried rather than returned: on a stream socket it
/// means a signal arrived before anything was sent, so nothing was partly
/// delivered, and returning it would fail a handoff over an unrelated signal.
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
    // SAFETY: `msghdr` is a plain C struct with padding the kernel reads.
    // Zeroing it is the standard initialisation, and every field this call
    // uses is assigned immediately below.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg.0.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = control_len as _;

    // SAFETY: `msg.msg_control` points at `cmsg`, which lives for the whole
    // function and is aligned for `cmsghdr`. `one_fd_cmsg_space` checked that
    // one descriptor's control message fits in it, so `CMSG_FIRSTHDR`
    // addresses memory inside the buffer and `CMSG_DATA` has room for one
    // descriptor after the header.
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
        // SAFETY: `stream` owns the socket for the whole call, and `msg`
        // points at an iovec, a header slice and a control buffer that all
        // outlive it.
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
    // `fd` was passed to the kernel by number, so `file` must stay open until
    // `sendmsg` returns. It is dropped explicitly here so that a later edit
    // shortening a scope cannot close it earlier.
    drop(file);

    if sent != header.len() {
        return Err(std::io::Error::other(format!(
            "a preview header was sent short: {sent} of {} bytes",
            header.len()
        )));
    }
    Ok(())
}

/// The size of one file descriptor in an `SCM_RIGHTS` payload.
const SIZE_OF_FD: usize = std::mem::size_of::<libc::c_int>();

/// The fixed ancillary buffer's size. `CMSG_SPACE(sizeof(int))` is 24 on
/// 64-bit Linux, well below this. [`one_fd_cmsg_space`] returns an error
/// rather than overflowing if a platform needs more.
const ONE_FD_CMSG_BYTES: usize = 64;

/// Ancillary space for exactly one descriptor, aligned for `struct cmsghdr`.
///
/// A bare `[u8; N]` is aligned to one byte, and `CMSG_FIRSTHDR` returns a
/// pointer into it that is written through as a `cmsghdr`. On a misaligned
/// buffer that write is undefined behaviour, so the alignment is declared
/// explicitly and checked by the assertion below.
#[repr(C, align(8))]
struct OneFdCmsg([u8; ONE_FD_CMSG_BYTES]);

const _: () = assert!(std::mem::align_of::<libc::cmsghdr>() <= 8);

/// `CMSG_SPACE(sizeof(int))`, or an error if it exceeds the fixed buffer.
fn one_fd_cmsg_space() -> std::io::Result<usize> {
    // SAFETY: `CMSG_SPACE` is arithmetic over its argument. It reads no memory
    // and dereferences nothing. It is `unsafe` only because libc declares the
    // whole `CMSG_*` family that way, and most of that family takes pointers.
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
/// **The only route to that socket in a production build.** It is in this
/// module because it reads the private file out of a [`VerifiedPreview`], and
/// there is deliberately **no public accessor for the raw descriptor**: the
/// verified length bounds the served bytes only if no caller can take the file
/// out, and otherwise `into_reader`, which applies the bound, is the only way
/// to the bytes. The raw senders beside it are compiled only under the
/// `testing` feature, so outside a test every header on this socket comes
/// from a verified preview.
///
/// The socket carries the verified descriptor and the verified length, never
/// the path: reopening the name would reintroduce the symlink swap that the
/// descriptor check excluded. The header's length is the one measured at
/// verification, not a fresh `fstat`, and the receiver bounds its read by it,
/// because the file may grow afterwards while the resident writes to it.
///
/// `session` is the device the tunnel authenticated, taken from the inbound
/// message and never from the frame body. It makes the receiver's "one live
/// token per session" rule apply to the requesting device. It is sent on this
/// socket rather than in the announcement because the two messages are not
/// ordered relative to each other.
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
