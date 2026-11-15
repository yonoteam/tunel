//! The descriptor handoff, end to end: the real sender in `tunel-cp` against
//! the real listener here.
//!
//! The two halves are driven together on purpose. A test that re-implements
//! the sending half proves only that the test agrees with itself, and the one
//! thing this socket exists to get right — a `sendmsg` whose ancillary
//! descriptor is redeemed by the single `recvmsg` that consumes its bytes —
//! lives exactly in the pairing of the two.
//!
//! Several properties here are measured with a **socket pair** rather than a
//! file. One end reaches end-of-file when every descriptor referring to the
//! other is closed, so sending one half over the handoff socket turns "was the
//! descriptor dropped?" into a question with a definite answer and no sleep:
//! EOF means every copy is closed, and a read that does not return means
//! someone still holds one. `a_held_descriptor_is_not_closed_underneath_the_desk`
//! is the positive control for that reading — without it, a listener that
//! dropped *everything* would satisfy every refusal test here.
//!
//! The read is asynchronous, and that is not incidental. A blocking read on a
//! thread would never return if the far end were **leaked** rather than held,
//! and the runtime waits for its blocking tasks at shutdown — so the very
//! mutation these tests exist to catch would present as a hung suite instead
//! of a failed assertion. Measured: with the descriptor `mem::forget`ed on the
//! refusal path, an earlier blocking version of this file hung rather than
//! failing.

use proto::testing::{wait_async, window_async, WAIT};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::time::Duration;

use proto::preview::{PreviewHeader, PREVIEW_MAX_BYTES};
use tunel_cp::preview::send_preview_fd;
use tunneld::preview::{Clock, HeldPreview, TokenStore};

// -------------------------------------------------------------- fixtures

/// A listener bound on `sock`, serving into a store the test can inspect.
struct Listening {
    store: TokenStore,
    _task: tokio::task::JoinHandle<()>,
}

impl Listening {
    /// The descriptor handed over under `token`, waited for rather than
    /// slept for.
    async fn wait_for_token(&self, token: &str) -> HeldPreview {
        let store = &self.store;
        wait_async(
            &format!("a descriptor under the token {token:?}"),
            || async move { Ok(store.redeem(token)) },
        )
        .await
    }

    /// How many descriptors are held, waiting to be redeemed.
    fn held_descriptors(&self) -> usize {
        self.store.held()
    }
}

async fn spawn_preview_listener(sock: &Path) -> Listening {
    let listener = tunneld::preview::bind(sock).expect("bind the preview socket");
    let store = TokenStore::new(Clock::system());
    let serving = store.clone();
    let task = tokio::spawn(async move { tunneld::preview::serve(listener, serving).await });
    Listening { store, _task: task }
}

/// The device every handoff here belongs to. Named rather than repeated: the
/// session is what owns a token, so a test that meant two sessions and wrote
/// one string twice would be measuring the retirement rule by accident.
const SENDER: &str = "phone-a";

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn write_and_open(path: std::path::PathBuf, bytes: &[u8]) -> File {
    std::fs::write(&path, bytes).unwrap();
    File::open(&path).unwrap()
}

/// The headers a correct sender would never write, sent down the real
/// transport.
///
/// `send_header_and_fd` is the same call `send_preview_fd` makes, with the
/// header it would have built replaced by whatever this test wants. A second
/// `SCM_RIGHTS` send written here instead would be the one thing this socket
/// exists to get right, implemented twice, with the copy under test being the
/// one nothing checks.
fn send_raw(sock: &Path, header: &[u8], fd: impl Into<OwnedFd>) {
    let fd: OwnedFd = fd.into();
    tunel_cp::preview::send_header_and_fd(sock, header, File::from(fd)).unwrap();
}

/// Two connected ends, of which the second is the one to hand over.
///
/// A socket pair rather than a pipe so the surviving end can be read
/// asynchronously; see this file's own doc comment for why that matters.
fn linked_pair() -> (tokio::net::UnixStream, OwnedFd) {
    let (ours, theirs) = tokio::net::UnixStream::pair().unwrap();
    (ours, theirs.into_std().unwrap().into())
}

/// One `sendmsg` carrying several descriptors in a single `SCM_RIGHTS` control
/// message.
///
/// The only control message built by hand in this file, and it is here because
/// the real sender cannot produce this one: `send_header_and_fd` sends exactly
/// one descriptor.
///
/// How many is load-bearing, and not obvious. The receiving side sizes its
/// ancillary buffer with `CMSG_SPACE(sizeof(int))`, which on 64-bit Linux is
/// 24 bytes — a 16-byte header and 8 bytes of payload. *Two* descriptors
/// therefore fit exactly, and truncation never happens; it takes **three** to
/// overflow it, which is what makes the kernel install what fits and set
/// `MSG_CTRUNC`.
fn send_fds(sock: &Path, header: &[u8], fds: &[RawFd]) {
    #[repr(C, align(8))]
    struct CmsgBuf([u8; 64]);

    let stream = std::os::unix::net::UnixStream::connect(sock).unwrap();
    let mut cmsg = CmsgBuf([0u8; 64]);
    let payload = std::mem::size_of_val(fds);
    // SAFETY: `CMSG_SPACE` is const arithmetic over its argument — it reads no
    // memory and dereferences nothing. It is `unsafe` only because libc emits
    // the whole `CMSG_*` family that way, most of which does take pointers.
    let space = unsafe { libc::CMSG_SPACE(payload as libc::c_uint) } as usize;
    assert!(space <= cmsg.0.len());

    let mut iov = libc::iovec {
        iov_base: header.as_ptr() as *mut libc::c_void,
        iov_len: header.len(),
    };
    // SAFETY: mirrors the sender under test — a zeroed `msghdr` whose iovec
    // and control buffer both live on this frame for the whole call.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg.0.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = space as _;
    // SAFETY: `space` is `CMSG_SPACE(payload)` for this call's own `fds` and
    // has been checked to fit `cmsg`, which is aligned for `cmsghdr` — so the
    // header and a payload of exactly this many descriptors are inside it.
    // The count is the caller's and is the whole point of this helper: two
    // descriptors fit the receiver's buffer exactly and three do not.
    unsafe {
        let hdr = libc::CMSG_FIRSTHDR(&msg);
        assert!(!hdr.is_null());
        (*hdr).cmsg_level = libc::SOL_SOCKET;
        (*hdr).cmsg_type = libc::SCM_RIGHTS;
        (*hdr).cmsg_len = libc::CMSG_LEN(payload as libc::c_uint) as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr().cast::<u8>(), libc::CMSG_DATA(hdr), payload);
        let n = libc::sendmsg(stream.as_raw_fd(), &msg, 0);
        assert!(n >= 0, "{}", std::io::Error::last_os_error());
    }
}

/// How many descriptors **this process** holds on `path`.
///
/// The listener runs in this process, so `/proc/self/fd` names its descriptors
/// as well as the test's, and a count of one after a handoff means the desk is
/// holding the file.
///
/// This is the regular-file counterpart of the socket-pair EOF trick above,
/// and it exists because a socket pair is no longer a legal preview
/// descriptor: the receiver refuses anything that is not `S_ISREG`, so a test
/// that handed one over would be refused on sight and would pass no matter
/// what happened to the check it was written for. A stand-in the receiver
/// rejects for its own reasons makes every refusal test around it vacuous,
/// which is worse than having no test — so the tests below hand over the thing
/// a real handoff carries, and observe it here.
fn open_count(path: &Path) -> usize {
    let want = std::fs::canonicalize(path).expect("the file to count descriptors on");
    std::fs::read_dir("/proc/self/fd")
        .expect("/proc/self/fd")
        .filter_map(Result::ok)
        .filter(|e| std::fs::read_link(e.path()).ok().as_deref() == Some(want.as_path()))
        .count()
}

/// Sends `header` with an open descriptor on a fresh regular file, and returns
/// that file's path for [`open_count`] to be asked about.
///
/// The sender's own copy is closed inside `send_raw`, which takes the `File` by
/// value — so after this returns, every descriptor on the path belongs to the
/// listener.
fn send_file(
    sock: &Path,
    dir: &tempfile::TempDir,
    name: &str,
    header: &[u8],
) -> std::path::PathBuf {
    let path = dir.path().join(name);
    let f = write_and_open(path.clone(), b"<p>a preview</p>");
    send_raw(sock, header, f);
    path
}

/// Asserts that the listener let go of the descriptor it was handed.
///
/// The wait is the load-bearing part. A refusal is the *absence* of an
/// arrival, so a count read too early is zero for the wrong reason — the
/// message is still sitting in the socket's buffer, where an in-flight
/// `SCM_RIGHTS` descriptor belongs to the kernel and to no process's table. So
/// a second, valid handoff is landed first: the listener accepts sequentially,
/// and a token in the store from a *later* connection means the earlier one
/// has been accepted and its task spawned.
///
/// After that the count is polled rather than sampled once, and the reason is
/// the failure this is written to catch: a listener that *held* the descriptor
/// keeps the count at one for the whole deadline and fails, while one that
/// dropped it reads zero. The poll cannot turn a held descriptor into a
/// passing test.
async fn assert_dropped(daemon: &Listening, sock: &Path, dir: &tempfile::TempDir, path: &Path) {
    let sentinel = format!("sentinel-{}", path.file_name().unwrap().to_string_lossy());
    send_file(
        sock,
        dir,
        "sentinel.pdf",
        format!(r#"{{"token":"{sentinel}","kind":"pdf","len":1}}"#).as_bytes(),
    );
    daemon.wait_for_token(&sentinel).await;

    let what = format!("the listener to let go of {}", path.display());
    wait_async(&what, || async move {
        Ok((open_count(path) == 0).then_some(()))
    })
    .await;
}

/// Reads to end-of-file, or gives up. `None` means somebody still holds the
/// far end — the read never finished.
async fn read_to_eof(mut r: tokio::net::UnixStream) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt;

    let read = async move {
        let mut buf = Vec::new();
        r.read_to_end(&mut buf).await.unwrap();
        buf
    };
    tokio::time::timeout(WAIT, read).await.ok()
}

// ----------------------------------------------------------------- tests

/// The descriptor that arrives reads the bytes the sender opened — the whole
/// point of the socket. Mutation: have the listener `open` the header's path
/// instead (it has none, so there is nothing to reopen), or drop the
/// ancillary data and keep only the header.
#[tokio::test]
async fn a_descriptor_arrives_and_reads_the_bytes_the_sender_opened() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let f = write_and_open(dir.path().join("a.pdf"), b"%PDF-1.7 hello");
    send_preview_fd(
        &sock,
        &PreviewHeader {
            token: "t1".into(),
            kind: "pdf".into(),
            len: 14,
            session: SENDER.into(),
        },
        f,
    )
    .unwrap();

    let held = daemon.wait_for_token("t1").await;
    assert_eq!(held.kind(), "pdf");
    assert_eq!(held.len(), 14);
    let mut got = Vec::new();
    held.into_reader().read_to_end(&mut got).unwrap();
    assert_eq!(got, b"%PDF-1.7 hello");
}

/// A descriptor with no token can never be redeemed, so holding it is a leak
/// with no upside. Measured by EOF on the pair's surviving end: the listener's
/// copy of the write end must be gone.
#[tokio::test]
async fn a_header_naming_no_token_is_dropped_with_its_descriptor() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let path = send_file(&sock, &dir, "no-token.pdf", br#"{"kind":"pdf","len":1}"#);

    assert_dropped(&daemon, &sock, &dir, &path).await;
    assert_eq!(daemon.held_descriptors(), 1, "only the sentinel is held");
}

/// An empty token is the same nothing as an absent one: it names no
/// redeemable preview, so it must not put one on the desk.
#[tokio::test]
async fn a_header_naming_an_empty_token_is_dropped_with_its_descriptor() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let path = send_file(
        &sock,
        &dir,
        "empty-token.pdf",
        br#"{"token":"","kind":"pdf","len":1}"#,
    );

    assert_dropped(&daemon, &sock, &dir, &path).await;
    assert_eq!(daemon.held_descriptors(), 1, "only the sentinel is held");
}

/// The positive control for every EOF assertion above: a descriptor that
/// *was* accepted stays open. Without this, a listener that closed everything
/// it received would pass all the refusal tests.
#[tokio::test]
async fn a_held_descriptor_is_not_closed_underneath_the_desk() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let path = send_file(
        &sock,
        &dir,
        "held.pdf",
        br#"{"token":"t1","kind":"pdf","len":1}"#,
    );
    daemon.wait_for_token("t1").await;

    assert_eq!(
        open_count(&path),
        1,
        "the accepted descriptor was closed underneath the desk"
    );
}

/// A header whose bytes do not parse names nothing, and travels with a
/// descriptor for whatever the sender meant. Both go.
#[tokio::test]
async fn a_header_that_is_not_json_is_dropped_with_its_descriptor() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let path = send_file(&sock, &dir, "not-json.pdf", b"not json at all\n");

    assert_dropped(&daemon, &sock, &dir, &path).await;
    assert_eq!(daemon.held_descriptors(), 1, "only the sentinel is held");
}

/// A header too large for the one fixed buffer this socket reads into cannot
/// be completed by a second read — the descriptor rides the first `recvmsg`
/// and a second one would be a different message. So it is refused, with its
/// descriptor, rather than half-parsed.
#[tokio::test]
async fn a_header_larger_than_one_read_is_dropped_with_its_descriptor() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let padding = "p".repeat(tunneld::preview::MAX_HEADER_BYTES * 2);
    let header = format!(r#"{{"token":"t1","kind":"{padding}","len":1}}"#);
    let path = send_file(&sock, &dir, "long-header.pdf", header.as_bytes());

    assert_dropped(&daemon, &sock, &dir, &path).await;
    assert_eq!(daemon.held_descriptors(), 1, "only the sentinel is held");
}

/// A header naming a token but carrying no descriptor must not put a
/// redeemable entry on the desk: a token that resolves to no bytes is a route
/// that answers with nothing and cannot say why.
#[tokio::test]
async fn a_header_with_no_descriptor_holds_nothing() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let stream = std::os::unix::net::UnixStream::connect(&sock).unwrap();
    let mut stream = stream;
    stream
        .write_all(br#"{"token":"t1","kind":"pdf","len":1}"#)
        .unwrap();
    drop(stream);

    window_async(Duration::from_millis(200), "the listener reads the header").await;
    assert_eq!(daemon.held_descriptors(), 0);
}

/// A peer that connects and then says nothing must not delay the next
/// handoff. This socket is group-reachable rather than private to one
/// process, and the connection that stalls is bounded by a deadline measured
/// in seconds — a listener that read one connection to completion before
/// accepting the next would hand that peer the whole channel.
#[tokio::test]
async fn a_connection_that_sends_nothing_does_not_delay_the_next_handoff() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let _silent = std::os::unix::net::UnixStream::connect(&sock).unwrap();

    let f = write_and_open(dir.path().join("a.pdf"), b"<p>hi</p>");
    send_preview_fd(
        &sock,
        &PreviewHeader {
            token: "t1".into(),
            kind: "pdf".into(),
            len: 9,
            session: SENDER.into(),
        },
        f,
    )
    .unwrap();

    // `wait_for_token` gives up after `WAIT`, comfortably inside the
    // listener's own per-connection deadline: if the silent peer were being
    // waited out first, nothing would arrive in time.
    let held = daemon.wait_for_token("t1").await;
    assert_eq!(held.len(), 9);
}

/// A token stays redeemable after it has been served. A reload is a second
/// GET, and a viewer paging a PDF asks many times for one document; a token
/// spent by its first request answers every one after it with a blank frame.
///
/// Measured through the real socket rather than on the store alone, because
/// what a redemption hands back has to be a *reader of its own*: two readers
/// sharing the descriptor's file offset would each be served the half of the
/// document the other did not read, and the store test cannot see that the
/// descriptor crossing this socket is the one they share.
#[tokio::test]
async fn a_handed_over_preview_is_still_readable_on_a_reload() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let f = write_and_open(dir.path().join("a.pdf"), b"<p>hi</p>");
    send_preview_fd(
        &sock,
        &PreviewHeader {
            token: "t1".into(),
            kind: "pdf".into(),
            len: 9,
            session: SENDER.into(),
        },
        f,
    )
    .unwrap();

    let first = daemon.wait_for_token("t1").await;
    let mut got = Vec::new();
    first.into_reader().read_to_end(&mut got).unwrap();
    assert_eq!(got, b"<p>hi</p>");

    let reload = daemon
        .store
        .redeem("t1")
        .expect("the reload found no token");
    let mut again = Vec::new();
    reload.into_reader().read_to_end(&mut again).unwrap();
    assert_eq!(again, b"<p>hi</p>", "the reload was served an empty body");
    assert_eq!(daemon.held_descriptors(), 1);
}

/// The session rides the header, so a second handoff from the same phone
/// retires the first one's token — and closes the file it named.
///
/// It travels with the descriptor rather than on the announcement that reaches
/// the phone, because those are two sockets with no ordering between them.
/// This is the end of that: one arrival decides both what the token redeems
/// and whose it is.
#[tokio::test]
async fn a_second_handoff_from_one_session_retires_the_first() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let first = send_file(
        &sock,
        &dir,
        "a.pdf",
        format!(r#"{{"token":"t1","kind":"pdf","len":1,"session":"{SENDER}"}}"#).as_bytes(),
    );
    daemon.wait_for_token("t1").await;
    assert_eq!(open_count(&first), 1, "the first handoff was never held");

    let f = write_and_open(dir.path().join("b.pdf"), b"<p>hi</p>");
    send_preview_fd(
        &sock,
        &PreviewHeader {
            token: "t2".into(),
            kind: "pdf".into(),
            len: 9,
            session: SENDER.into(),
        },
        f,
    )
    .unwrap();
    daemon.wait_for_token("t2").await;

    assert!(
        daemon.store.redeem("t1").is_none(),
        "the retired token still redeems"
    );
    assert_eq!(
        open_count(&first),
        0,
        "the retired preview's descriptor is still open"
    );
}

/// The bytes served stop at the length the header named, not at the end of
/// whatever the descriptor now points at. The verified length was measured
/// before the handoff and the file is free to grow afterwards — a resident
/// writing to its own working directory is the ordinary case.
#[tokio::test]
async fn the_reader_stops_at_the_length_the_header_named() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let path = dir.path().join("grows.pdf");
    let f = write_and_open(path.clone(), b"first");
    send_preview_fd(
        &sock,
        &PreviewHeader {
            token: "t1".into(),
            kind: "pdf".into(),
            len: 5,
            session: SENDER.into(),
        },
        f,
    )
    .unwrap();
    std::fs::write(&path, b"first and then a great deal more").unwrap();

    let held = daemon.wait_for_token("t1").await;
    let mut got = Vec::new();
    held.into_reader().read_to_end(&mut got).unwrap();
    assert_eq!(got, b"first");
}

/// The socket is group-reachable at 0660 after bind. `tunneld` runs under
/// `UMask=0077`, so a socket left to the umask is 0600 — no group bits at
/// all — and `tunel-cp`, which runs as the operator and not as `tunneld`,
/// could never connect to it. The widening is done after bind for that
/// reason, and this measures the mode rather than the intention.
#[tokio::test]
async fn the_socket_is_group_reachable_after_bind() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let previous = unsafe { libc::umask(0o077) };
    let _listener = tunneld::preview::bind(&sock).unwrap();
    unsafe { libc::umask(previous) };

    let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o660, "mode was {mode:#o}");
}

/// Binding replaces a socket file left behind by a previous run. A daemon
/// that refused to start because its own stale socket was in the way would
/// need a hand after every unclean stop.
#[tokio::test]
async fn binding_replaces_a_socket_left_behind() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let first = tunneld::preview::bind(&sock).unwrap();
    drop(first);
    let _second = tunneld::preview::bind(&sock).expect("rebind over the stale socket");
}

/// The descriptor that crosses the socket is the one that was verified, not
/// the path it was verified through. The name is replaced with different
/// content between the verification and the handoff — which is the symlink
/// window the descriptor re-check exists to close — and the bytes that arrive
/// are still the verified ones.
///
/// There is no accessor that could do otherwise: `hand_over` reads the file
/// out of a `VerifiedPreview` inside the module that owns it, and nothing
/// public takes the descriptor back out.
#[tokio::test]
async fn a_verified_preview_hands_over_the_descriptor_that_was_verified() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("a.pdf");
    std::fs::write(&path, b"%PDF-1.7 verified").unwrap();
    let verified = tunel_cp::preview::open_preview(&root, "a.pdf").expect("verifiable");

    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"<p>something else entirely</p>").unwrap();

    tunel_cp::preview::hand_over(&sock, SENDER, "t1", verified).unwrap();

    let held = daemon.wait_for_token("t1").await;
    assert_eq!(held.kind(), "pdf", "the kind was decided at verification");
    assert_eq!(held.len(), b"%PDF-1.7 verified".len() as u64);
    let mut got = Vec::new();
    held.into_reader().read_to_end(&mut got).unwrap();
    assert_eq!(got, b"%PDF-1.7 verified");
}

/// A PDF is the only kind this daemon holds. A header naming any other kind
/// is refused where it arrives — its descriptor closed and no token minted —
/// rather than left for the route to refuse later: the socket is reachable by
/// a resident on purpose, and a token for a kind nothing serves would still
/// retire the session's live one.
///
/// Driven through the socket because that is the only way in: `receive_one`
/// is private, and what matters is what a connection can leave in the store.
#[tokio::test]
async fn a_handoff_header_of_any_kind_but_pdf_is_refused() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    // The session's live token, which a refused handoff must leave alone.
    send_file(
        &sock,
        &dir,
        "live.pdf",
        format!(r#"{{"token":"t-live","kind":"pdf","len":1,"session":"{SENDER}"}}"#).as_bytes(),
    );
    daemon.wait_for_token("t-live").await;

    let mut sentinels = 0;
    for (name, token, kind) in [
        ("page.pdf", "t-html", "html"),
        ("notes.pdf", "t-txt", "txt"),
        ("loud.pdf", "t-upper", "PDF"),
        ("blank.pdf", "t-empty", ""),
    ] {
        let header =
            format!(r#"{{"token":"{token}","kind":"{kind}","len":1,"session":"{SENDER}"}}"#);
        let path = send_file(&sock, &dir, name, header.as_bytes());
        assert_dropped(&daemon, &sock, &dir, &path).await;
        sentinels += 1;
        assert!(
            daemon.store.redeem(token).is_none(),
            "a handoff of kind {kind:?} minted a token"
        );
        assert_eq!(
            daemon.held_descriptors(),
            sentinels + 1,
            "only the live token and the sentinels are held after a handoff of kind {kind:?}"
        );
    }
    assert!(
        daemon.store.redeem("t-live").is_some(),
        "a refused handoff retired the session's live token"
    );

    // And the one kind there is, is held. With the field an older control
    // plane still writes beside it, which this link ignores like any other
    // it does not know.
    send_file(
        &sock,
        &dir,
        "real.pdf",
        format!(r#"{{"token":"t-pdf","kind":"pdf","len":1,"session":"{SENDER}","scripts":true}}"#)
            .as_bytes(),
    );
    assert_eq!(daemon.wait_for_token("t-pdf").await.kind(), "pdf");
}

/// A message carrying more descriptors than the ancillary buffer can hold is
/// refused, and **every descriptor the kernel installed** is closed.
///
/// Three, because two fit exactly (see `send_fds`). The kernel delivers what
/// fits and sets `MSG_CTRUNC`, so the check for that flag has to come *after*
/// the descriptors are taken into owners: checked before, the ones that did
/// arrive stay open in this process with nothing able to name them and nothing
/// able to close them — a leak no count of what is on the desk can see.
#[tokio::test]
async fn a_message_carrying_more_descriptors_than_fit_is_refused_with_all_closed() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let (first, first_fd) = linked_pair();
    let (second, second_fd) = linked_pair();
    let (third, third_fd) = linked_pair();
    send_fds(
        &sock,
        br#"{"token":"t1","kind":"pdf","len":1}"#,
        &[
            first_fd.as_raw_fd(),
            second_fd.as_raw_fd(),
            third_fd.as_raw_fd(),
        ],
    );
    drop(first_fd);
    drop(second_fd);
    drop(third_fd);

    for (n, end) in [first, second, third].into_iter().enumerate() {
        assert_eq!(
            read_to_eof(end).await,
            Some(Vec::new()),
            "descriptor {n} was left open by the listener"
        );
    }
    assert_eq!(daemon.held_descriptors(), 0);
}

/// A message carrying **two** descriptors is refused, and both are closed.
///
/// Two is the obscure case, and it needs its own test because it does not go
/// the way the three-descriptor one does. `CMSG_SPACE(sizeof(int))` is 24
/// bytes with 8 of payload, so two descriptors fit *exactly*: nothing is
/// truncated, `MSG_CTRUNC` is never set, and the message is refused by the
/// arm that counts descriptors rather than by the flag.
///
/// That arm closes both, but for a reason a refactor could quietly remove: one
/// of the two is a `Option<OwnedFd>` produced by `pop()` in the match
/// scrutinee, closed because a scrutinee temporary drops at the end of the
/// match, and the other is still in the vector. Neither has a name in the arm
/// that drops it.
#[tokio::test]
async fn a_message_carrying_two_descriptors_is_refused_with_both_closed() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let (first, first_fd) = linked_pair();
    let (second, second_fd) = linked_pair();
    send_fds(
        &sock,
        br#"{"token":"t1","kind":"pdf","len":1}"#,
        &[first_fd.as_raw_fd(), second_fd.as_raw_fd()],
    );
    drop(first_fd);
    drop(second_fd);

    for (n, end) in [first, second].into_iter().enumerate() {
        assert_eq!(
            read_to_eof(end).await,
            Some(Vec::new()),
            "descriptor {n} was left open by the listener"
        );
    }
    assert_eq!(daemon.held_descriptors(), 0);
}

/// A length past the ceiling is refused **at the door**, by the receiver.
///
/// `PREVIEW_MAX_BYTES` was enforced only by the sender, which is a check the
/// receiver does not have. This socket is 0660 group `tunel-link` — the same
/// group that makes the updater's staging socket reachable by a resident on
/// purpose — so "the sender checked" describes only the sender that meant to.
/// Anything in that group can connect here directly and write its own header.
///
/// What that bought, before this check existed: a header claiming eight
/// gibibytes beside a descriptor on `/dev/zero`, and a route that reserved the
/// eight gibibytes and read them. `/dev/zero` never returns end-of-file, so the
/// read finishes only when the machine is out of memory or Rust's allocation
/// error handler aborts — and the process it aborts is the one that terminates
/// the phone's Noise session and holds every device key.
///
/// The two checks are independent and both are needed: this one bounds the
/// number, and `a_descriptor_that_is_not_a_regular_file_is_refused` bounds what
/// the descriptor may be. A `/dev/zero` handoff claiming a length *under* the
/// ceiling passes this check and is stopped by that one.
#[tokio::test]
async fn a_handoff_claiming_more_than_the_ceiling_is_refused() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let over = PREVIEW_MAX_BYTES + 1;
    let f = write_and_open(dir.path().join("small.pdf"), b"claims to be huge");
    send_raw(
        &sock,
        format!(r#"{{"token":"t1","kind":"pdf","len":{over}}}"#).as_bytes(),
        f,
    );

    // Settled rather than raced: the refusal is the absence of an arrival, so
    // a bare assertion could pass simply by being asked too early. The control
    // below is what makes the wait meaningful.
    window_async(Duration::from_millis(100), "the listener reads the header").await;
    assert!(
        daemon.store.redeem("t1").is_none(),
        "a length past the ceiling was accepted"
    );
    assert_eq!(daemon.held_descriptors(), 0);

    // The control: the same handoff at exactly the ceiling is accepted, so
    // the refusal above is the number and not the listener refusing whatever
    // this test sends. The file is small and its declared length is not — the
    // door checks the header, and the read is bounded separately.
    let f = write_and_open(dir.path().join("edge.pdf"), b"at the ceiling");
    send_raw(
        &sock,
        format!(r#"{{"token":"t2","kind":"pdf","len":{PREVIEW_MAX_BYTES}}}"#).as_bytes(),
        f,
    );
    daemon.wait_for_token("t2").await;
}

/// A descriptor that is not a regular file is refused, and closed.
///
/// The receiver trusted the *nature* of what arrived as much as it trusted the
/// length. A character device, a FIFO or a socket has no end and no size: the
/// length in the header is then the only thing bounding the read, which is to
/// say the attacker's own number bounds it. `/dev/zero` is the concrete case —
/// it answers every `pread` in full, forever.
///
/// A socket pair carries the assertion because its surviving end reaches
/// end-of-file exactly when every copy of the other is closed, which is the
/// only definite answer to "was it dropped?" from outside this process.
/// `/dev/zero` is measured beside it because it is the device that made this
/// worth doing, even though its closure cannot be observed the same way.
#[tokio::test]
async fn a_descriptor_that_is_not_a_regular_file_is_refused() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let (reader, writer) = linked_pair();
    send_raw(&sock, br#"{"token":"t1","kind":"pdf","len":16}"#, writer);
    assert_eq!(
        read_to_eof(reader).await,
        Some(Vec::new()),
        "a socket was accepted as a preview, or was leaked rather than closed"
    );
    assert!(daemon.store.redeem("t1").is_none());
    assert_eq!(daemon.held_descriptors(), 0);
}

/// The attack as it would actually be written: `/dev/zero`, which answers every
/// read of it in full and forever.
///
/// Its own test rather than a second half of the one above, so that what
/// refuses it is not in doubt. **The length is deliberately tiny.** An earlier
/// version named `33554432` — `PREVIEW_MAX_BYTES` to the byte, passing the
/// ceiling check by one — which coupled this to a number it is not testing: with
/// the ceiling lowered and `is_file` neutered together, it passed, refused by a
/// check that had been moved rather than by the one under test. Sixteen bytes
/// clears every ceiling this daemon could ever have, so the only thing left that
/// can refuse this handoff is the file type.
#[tokio::test]
async fn a_character_device_is_refused_however_small_it_claims_to_be() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    send_raw(
        &sock,
        br#"{"token":"t1","kind":"pdf","len":16}"#,
        File::open("/dev/zero").unwrap(),
    );

    // Landed rather than slept for: a valid handoff that arrives after it is
    // proof the listener got that far, so the absence below is a refusal and
    // not a message still in flight.
    let path = send_file(
        &sock,
        &dir,
        "sentinel.pdf",
        br#"{"token":"sentinel","kind":"pdf","len":1}"#,
    );
    daemon.wait_for_token("sentinel").await;
    assert_eq!(open_count(&path), 1, "the sentinel itself was not held");

    assert!(
        daemon.store.redeem("t1").is_none(),
        "a character device was accepted as a preview"
    );
    assert_eq!(daemon.held_descriptors(), 1, "only the sentinel is held");
}
