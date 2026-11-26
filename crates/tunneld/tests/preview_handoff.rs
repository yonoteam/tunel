//! These tests exercise the real `tunel-cp` sender against the real preview listener.
//! Descriptor transfer depends on `sendmsg` ancillary data reaching the `recvmsg` that
//! consumes its bytes, so independently reimplementing the sender would miss transport
//! incompatibilities. Regular-file tests count listener descriptors through
//! `/proc/self/fd`. Socket-pair tests detect closure through EOF after every copy of
//! the other end closes. A timeout means a copy remains open. The accepted-file control
//! `a_held_descriptor_is_not_closed_underneath_the_desk` prevents a listener that drops
//! everything from passing refusal checks. Use asynchronous socket reads: leaking a
//! descriptor with `mem::forget` was measured to hang the blocking-read version because
//! runtime shutdown waited for the blocked task.

use proto::testing::{wait_async, window_async, WAIT};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::time::Duration;

use proto::preview::{PreviewHeader, PREVIEW_MAX_BYTES};
use tunel_cp::preview::send_preview_fd;
use tunneld::preview::{Clock, HeldPreview, TokenStore};

struct Listening {
    store: TokenStore,
    _task: tokio::task::JoinHandle<()>,
}

impl Listening {
    async fn wait_for_token(&self, token: &str) -> HeldPreview {
        let store = &self.store;
        wait_async(
            &format!("a descriptor under the token {token:?}"),
            || async move { Ok(store.redeem(token)) },
        )
        .await
    }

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

/// This constant names one session id because token retirement is per session.
/// Accidentally reusing a literal for two intended sessions would test retirement
/// instead of isolation.
const SENDER: &str = "phone-a";

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn write_and_open(path: std::path::PathBuf, bytes: &[u8]) -> File {
    std::fs::write(&path, bytes).unwrap();
    File::open(&path).unwrap()
}

/// Send invalid headers through the production `send_header_and_fd` transport used by
/// `send_preview_fd`. Reimplementing its `SCM_RIGHTS` send here would duplicate the
/// operation being tested.
fn send_raw(sock: &Path, header: &[u8], fd: impl Into<OwnedFd>) {
    let fd: OwnedFd = fd.into();
    tunel_cp::preview::send_header_and_fd(sock, header, File::from(fd)).unwrap();
}

/// The helper uses a socket pair so closure can be read asynchronously. Blocking
/// readers can hang runtime shutdown under descriptor-leak mutations.
fn linked_pair() -> (tokio::net::UnixStream, OwnedFd) {
    let (ours, theirs) = tokio::net::UnixStream::pair().unwrap();
    (ours, theirs.into_std().unwrap().into())
}

/// Construct a multi-descriptor `SCM_RIGHTS` message because the production sender sends
/// exactly one descriptor. On 64-bit Linux, the receiver’s `CMSG_SPACE(sizeof(int))` buffer
/// is 24 bytes: a 16-byte header plus 8 payload bytes. Two descriptors fit without
/// truncation. Three overflow it, causing the kernel to install those that fit and set
/// `MSG_CTRUNC`.
fn send_fds(sock: &Path, header: &[u8], fds: &[RawFd]) {
    #[repr(C, align(8))]
    struct CmsgBuf([u8; 64]);

    let stream = std::os::unix::net::UnixStream::connect(sock).unwrap();
    let mut cmsg = CmsgBuf([0u8; 64]);
    let payload = std::mem::size_of_val(fds);
    // SAFETY: `CMSG_SPACE` computes space from an integer without reading memory or
    // dereferencing pointers. libc marks the entire `CMSG_*` family unsafe, including this
    // arithmetic operation.
    let space = unsafe { libc::CMSG_SPACE(payload as libc::c_uint) } as usize;
    assert!(space <= cmsg.0.len());

    let mut iov = libc::iovec {
        iov_base: header.as_ptr() as *mut libc::c_void,
        iov_len: header.len(),
    };
    // SAFETY: A zeroed `msghdr` is valid to initialize. Its iovec and control buffer remain
    // allocated on this stack frame throughout the call.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg.0.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = space as _;
    // SAFETY: The aligned `cmsg` buffer contains the checked `CMSG_SPACE(payload)` bytes
    // required for the header and all caller-supplied descriptors. The source slice
    // contains exactly `payload` bytes and does not overlap the control buffer. Two
    // descriptors fit the receiver buffer, while three trigger truncation.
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

/// The helper counts descriptors in `/proc/self/fd`, which includes both listener and
/// test descriptors. After the sender closes its copy, a count of one means the
/// listener retained the file. Use regular files to isolate other refusal checks: a
/// socket pair would be independently rejected by `S_ISREG`, allowing a broken header
/// check to pass.
fn open_count(path: &Path) -> usize {
    let want = std::fs::canonicalize(path).expect("the file to count descriptors on");
    std::fs::read_dir("/proc/self/fd")
        .expect("/proc/self/fd")
        .filter_map(Result::ok)
        .filter(|e| std::fs::read_link(e.path()).ok().as_deref() == Some(want.as_path()))
        .count()
}

/// The sender closes its own descriptor inside `send_raw`, which takes ownership. After
/// return, `open_count` can detect descriptors retained by the listener on the returned
/// path.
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

/// A zero count before receive could mean the descriptor is still queued in the kernel,
/// outside any process’s table. First await a valid handoff on a later connection:
/// sequential accepts establish that the earlier connection was accepted and its task
/// spawned. Then poll for zero. A retained descriptor remains counted through the deadline
/// and fails the assertion.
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

/// Return `None` on timeout, indicating that a copy of the other socket end remains open.
async fn read_to_eof(mut r: tokio::net::UnixStream) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt;

    let read = async move {
        let mut buf = Vec::new();
        r.read_to_end(&mut buf).await.unwrap();
        buf
    };
    tokio::time::timeout(WAIT, read).await.ok()
}

/// Dropping ancillary data must fail delivery. The header has no file path to reopen, so
/// received bytes must come from the sender’s open descriptor.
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

/// A missing token makes the descriptor unredeemable. Count regular-file descriptors after
/// a sentinel handoff to check that refusal closes it.
#[tokio::test]
async fn a_header_naming_no_token_is_dropped_with_its_descriptor() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let path = send_file(&sock, &dir, "no-token.pdf", br#"{"kind":"pdf","len":1}"#);

    assert_dropped(&daemon, &sock, &dir, &path).await;
    assert_eq!(daemon.held_descriptors(), 1, "only the sentinel is held");
}

/// An empty token cannot identify a redeemable preview and must not retain its descriptor.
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

/// Check that an accepted regular-file descriptor stays open. Otherwise a listener dropping
/// every handoff would pass the refusal tests.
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

#[tokio::test]
async fn a_header_that_is_not_json_is_dropped_with_its_descriptor() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let daemon = spawn_preview_listener(&sock).await;

    let path = send_file(&sock, &dir, "not-json.pdf", b"not json at all\n");

    assert_dropped(&daemon, &sock, &dir, &path).await;
    assert_eq!(daemon.held_descriptors(), 1, "only the sentinel is held");
}

/// Parse the header from one `recvmsg` buffer. Ancillary data accompanies that read, so a
/// second read cannot repeat the descriptor transfer. Refuse oversized headers and close
/// their descriptors.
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

/// The listener creates no redeemable token without a descriptor. The HTTP route could
/// not serve bytes for that entry.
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

/// A silent peer on this group-accessible socket must not serialize all handoffs behind its
/// connection deadline. Accept and process the next handoff concurrently.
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

    // The helper’s `WAIT` bound expires before the per-connection deadline, exposing a
    // listener that waits for the silent peer before accepting another handoff.
    let held = daemon.wait_for_token("t1").await;
    assert_eq!(held.len(), 9);
}

/// Reloads and PDF range requests redeem one token repeatedly. Each redemption must start
/// an independent reader on the handed-over descriptor. Sharing its file offset would serve
/// each reader only bytes not already read by the other. Test through the socket to cover
/// the actual transferred descriptor.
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

/// Carry session identity with the descriptor so insertion can retire that session’s
/// previous token and close its file. The phone announcement travels over another socket
/// with no cross-socket ordering, so it cannot supply this ownership reliably.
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

/// Serve only the header’s verified length. A resident can continue writing the file after
/// verification and handoff.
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

/// The listener applies mode `0660` after bind. Under `UMask=0077`, leaving the socket
/// at `0600` prevents the operator’s control plane from connecting to the daemon’s
/// socket.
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

/// Replace stale socket files on bind so an unclean stop does not require operator cleanup
/// before restart.
#[tokio::test]
async fn binding_replaces_a_socket_left_behind() {
    let dir = tempdir();
    let sock = dir.path().join("preview.sock");
    let first = tunneld::preview::bind(&sock).unwrap();
    drop(first);
    let _second = tunneld::preview::bind(&sock).expect("rebind over the stale socket");
}

/// Replace the pathname after verification to prove handoff preserves the verified
/// descriptor. Reopening the pathname would transfer different bytes. The `hand_over`
/// implementation extracts the file from `VerifiedPreview` inside its owning module, with
/// no public descriptor accessor.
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

/// The listener rejects non-PDF kinds at socket ingress, before storing a token.
/// Residents can reach the socket directly, and an unservable kind would otherwise
/// retire the session’s usable token. Exercise the real socket because `receive_one` is
/// private and the stored result is the required property.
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

    // Accept `pdf` with the legacy `scripts` field. Unknown fields are ignored for
    // compatibility with older control planes.
    send_file(
        &sock,
        &dir,
        "real.pdf",
        format!(r#"{{"token":"t-pdf","kind":"pdf","len":1,"session":"{SENDER}","scripts":true}}"#)
            .as_bytes(),
    );
    assert_eq!(daemon.wait_for_token("t-pdf").await.kind(), "pdf");
}

/// Acquire ownership of every installed descriptor before checking `MSG_CTRUNC`. The kernel
/// installs those that fit even when truncating a three-descriptor message. Rejecting first
/// would leak installed descriptors outside the token store, so its entry count cannot
/// detect the leak.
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

/// Two descriptors fit the 24-byte ancillary buffer’s 8-byte payload without `MSG_CTRUNC`,
/// so rejection must use the descriptor count. Both must close: the `Option<OwnedFd>`
/// returned by `pop()` drops with the match scrutinee temporary, and the remaining
/// descriptor drops with the vector. Neither needs a binding in the refusal arm.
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

/// Enforce `PREVIEW_MAX_BYTES` at the receiver independently of the sender. Mode `0660` and
/// group `tunel-link` allow residents to submit arbitrary headers. An eight-gibibyte
/// `/dev/zero` claim could otherwise trigger that allocation and an unending read,
/// exhausting or aborting the daemon that holds device keys. The length and regular-file
/// checks prevent different failures: a `/dev/zero` handoff below the ceiling still needs
/// file-type rejection.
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

    // Allow time for header processing before checking absence. The accepted boundary-value
    // handoff also rules out rejecting all inputs.
    window_async(Duration::from_millis(100), "the listener reads the header").await;
    assert!(
        daemon.store.redeem("t1").is_none(),
        "a length past the ceiling was accepted"
    );
    assert_eq!(daemon.held_descriptors(), 0);

    // Accept exactly the ceiling to isolate length rejection from a broken listener. The
    // file is intentionally shorter than its declared length: header admission and bounded
    // reading are separate checks.
    let f = write_and_open(dir.path().join("edge.pdf"), b"at the ceiling");
    send_raw(
        &sock,
        format!(r#"{{"token":"t2","kind":"pdf","len":{PREVIEW_MAX_BYTES}}}"#).as_bytes(),
        f,
    );
    daemon.wait_for_token("t2").await;
}

/// The listener rejects and closes non-regular descriptors. A character device, FIFO or
/// socket may lack a finite file size, leaving reads bounded only by the
/// sender-controlled header length. The device `/dev/zero` fills every `pread`
/// indefinitely. A socket pair exposes descriptor closure through EOF, while the
/// separate character-device test covers `/dev/zero` directly.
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

/// The test uses a 16-byte `/dev/zero` claim to isolate file-type validation from the
/// size ceiling. A prior 33554432-byte claim was measured to pass when the ceiling was
/// lowered and `is_file` disabled together, because length rejection masked the missing
/// file-type check. Keep the claim well below `PREVIEW_MAX_BYTES`.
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

    // Await a later valid handoff before checking absence, establishing listener progress
    // beyond the character-device connection.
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
