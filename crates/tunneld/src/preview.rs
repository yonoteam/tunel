//! Receive open preview descriptors because this daemon's system user and
//! `ProtectHome=true` prevent opening resident files under the operator's
//! home. Use a separate socket as explained in [`proto::preview`].
//!
//! Read the header from one `recvmsg` buffer. A buffered reader can consume
//! the message bytes while discarding `SCM_RIGHTS`, losing the descriptor
//! without an error.
//!
//! Convert received descriptors to [`OwnedFd`] before validating anything.
//! Every error path then closes all received descriptors it does not retain.
//!
//! Bound reads by the header length, even if the file grows after handoff.
//! Both [`HeldPreview::into_reader`] and [`HeldPreview::into_reader_at`] apply
//! this limit, including clamping range offsets and counts.
//!
//! Independently enforce [`proto::preview::PREVIEW_MAX_BYTES`] and regular-file
//! status. The group-reachable socket accepts senders other than `tunel-cp`.
//! A length check alone would still accept `/dev/zero` under the limit, while
//! a file-type check alone would accept an oversized length.
//!
//! Allow repeated redemption for reloads and PDF byte-range requests. Each
//! reader uses an independent offset so concurrent requests cannot divide
//! the document between them.
//!
//! Refresh [`PREVIEW_IDLE`] on redemption, bounded by the fixed mint-time
//! [`PREVIEW_MAX_LIFETIME`]. This permits active reading while expiring unused
//! tokens and preventing indefinite renewal. Tests inject a [`Clock`] to
//! exercise the production windows without real-time waits.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::mem::size_of;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::Interest;
use tokio::net::{UnixListener, UnixStream};

use proto::payload::PREVIEW_KIND_PDF;
use proto::preview::{PreviewHeader, PREVIEW_MAX_BYTES};

/// The single `recvmsg` buffer's size limit exceeds the size of the three short
/// header fields. Refuse headers that do not fit instead of continuing a read
/// after ancillary data has already been received.
pub const MAX_HEADER_BYTES: usize = 4096;

/// The idle handoff deadline limits connections because each holds a task and
/// descriptor on a group-reachable socket. Normal senders write immediately
/// after connecting.
const HANDOFF_DEADLINE: Duration = Duration::from_secs(10);

/// The idle lifetime of a token. Each successful redemption restarts it,
/// subject to [`PREVIEW_MAX_LIFETIME`]. Expiry limits retained capability URLs
/// and open descriptors. It does not replace enrolment controls: tunnel peers
/// can already read resident files through authenticated sessions. The store
/// cap bounds descriptor retention because a token cannot be guessed to refresh
/// it.
///
/// Allow several minutes for PDF range paging and iOS web-view eviction
/// across phone locking. A minute-long expiry can interrupt these uses
/// without an explanatory `preview_refused` frame. The absolute lifetime
/// limit prevents token holders from retaining descriptors indefinitely.
pub const PREVIEW_IDLE: Duration = Duration::from_secs(120);

/// The maximum token lifetime, measured from mint time without renewal. An idle
/// timeout alone lets a token holder retain a capability and descriptor
/// indefinitely. After this limit, the phone must request a new preview.
pub const PREVIEW_MAX_LIFETIME: Duration = Duration::from_secs(600);

/// Release expired entries and their descriptor references even when no
/// further `put` or `redeem` occurs. Without a sweep, an unused preview can
/// retain an open descriptor until daemon restart. Both operations also
/// check expiry, so redemption refuses expired tokens without waiting for
/// this sweep.
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Clones share the open file but must use independent read offsets.
/// Repeated redemption supports reloads and range requests. Positional
/// reads through [`PreviewBytes`] prevent concurrent readers from each
/// receiving only the bytes the other did not consume.
#[derive(Debug, Clone)]
pub struct HeldPreview {
    file: Arc<File>,
    kind: String,
    len: u64,
}

impl HeldPreview {
    /// Test-only construction without file validation. The supplied length
    /// bounds reads. Production construction is private to `receive_one`,
    /// which receives and checks a descriptor from the handoff socket.
    /// Together with test-gated raw senders in `tunel-cp`, this prevents
    /// production callers from bypassing the descriptor-handoff path.
    #[cfg(feature = "testing")]
    pub fn new(file: File, kind: impl Into<String>, len: u64) -> Self {
        Self {
            file: Arc::new(file),
            kind: kind.into(),
            len,
        }
    }

    /// The handoff accepts only `pdf`. The route still maps the kind to a
    /// media type and refuses unsupported kinds.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The sender's verified length bounds reads, even if the file grows.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// A valid sender refuses empty files, which lack a PDF signature.
    /// This tests the held length rather than rechecking the file contents.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The reader applies the verified length so a caller cannot accidentally
    /// serve file growth beyond the advertised limit.
    pub fn into_reader(self) -> PreviewBytes {
        let len = self.len;
        self.into_reader_at(0, len)
    }

    /// Support PDF range paging without reading from zero for each request.
    /// Clamp both arguments to the verified length: a start past the end
    /// returns no bytes, and an excessive count returns only what remains.
    ///
    /// The route still decides HTTP semantics, including 416 for an
    /// unsatisfiable range. Clamping enforces the read bound independently
    /// of that decision.
    pub fn into_reader_at(self, start: u64, want: u64) -> PreviewBytes {
        let at = start.min(self.len);
        let remaining = want.min(self.len - at);
        PreviewBytes {
            file: self.file,
            at,
            remaining,
        }
    }
}

/// Read positionally up to the verified length. Each reload or range
/// request maintains its own offset over the shared open file, so
/// concurrent requests cannot consume bytes intended for each other.
#[derive(Debug)]
pub struct PreviewBytes {
    file: Arc<File>,
    at: u64,
    remaining: u64,
}

impl Read for PreviewBytes {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let want = buf.len().min(self.remaining as usize);
        let n = self.file.read_at(&mut buf[..want], self.at)?;
        self.at += n as u64;
        self.remaining -= n as u64;
        Ok(n)
    }
}

/// Inject time in tests to exercise the production expiry constants
/// without waiting minutes or substituting shorter constants.
/// Production uses [`Clock::system`]. The test-only constructor avoids
/// carrying a stoppable manual clock in ordinary builds.
#[derive(Clone)]
pub struct Clock(Arc<dyn Fn() -> Instant + Send + Sync>);

impl Clock {
    pub fn system() -> Self {
        Self(Arc::new(Instant::now))
    }

    /// Test-only injection prevents ordinary builds from using a stopped
    /// clock that would leave tokens valid indefinitely.
    #[cfg(feature = "testing")]
    pub fn new(now: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        Self(Arc::new(now))
    }

    fn now(&self) -> Instant {
        (self.0)()
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::system()
    }
}

impl std::fmt::Debug for Clock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Clock")
    }
}

/// Clones share state. Hold the lock only for map operations, never
/// across an await or file read.
///
/// Enforce token lifetime and session replacement in the store rather
/// than requiring routes to apply them. Repeated redemption is allowed
/// until expiry. A session's second token removes its previous entry,
/// releasing the store's reference to that descriptor.
#[derive(Clone, Default)]
pub struct TokenStore {
    clock: Clock,
    windows: Windows,
    state: Arc<Mutex<State>>,
}

/// Each instance holds its expiry windows so walkthroughs can use shorter
/// windows through `Config::preview_expiry_ms` while default stores use the
/// production constants.
///
/// Expose one duration for both test windows through `Self::of`. Two
/// same-typed positional durations could be swapped and break expiry.
#[derive(Debug, Clone, Copy)]
struct Windows {
    idle: Duration,
    max: Duration,
}

impl Default for Windows {
    fn default() -> Self {
        Self {
            idle: PREVIEW_IDLE,
            max: PREVIEW_MAX_LIFETIME,
        }
    }
}

impl Windows {
    /// Walkthrough scenarios testing expiry need a single duration, independent
    /// of idle renewal.
    fn of(d: Duration) -> Self {
        Self { idle: d, max: d }
    }
}

#[derive(Default)]
struct State {
    by_token: HashMap<String, Entry>,
    live: HashMap<String, String>,
}

struct Entry {
    preview: HeldPreview,
    /// The idle deadline, refreshed only on successful redemption.
    idle_until: Instant,
    /// Fixed at mint time so redemption cannot extend the absolute lifetime.
    dies_at: Instant,
    /// The session whose binding is cleared when the token expires. Sessionless
    /// handoffs have no binding.
    session: Option<String>,
}

impl TokenStore {
    pub fn new(clock: impl Into<Clock>) -> Self {
        Self {
            clock: clock.into(),
            windows: Windows::default(),
            state: Arc::default(),
        }
    }

    /// Override both windows for walkthroughs observing expiry before a
    /// test deadline. Neither installer writes `Config::preview_expiry_ms`,
    /// so ordinary configs retain the production constants via [`Self::new`].
    pub fn expiring_in(clock: impl Into<Clock>, expiry: Duration) -> Self {
        Self {
            clock: clock.into(),
            windows: Windows::of(expiry),
            state: Arc::default(),
        }
    }

    /// The test wrapper supports handoffs without a session field, which cannot
    /// apply per-session replacement.
    ///
    /// Refuse duplicate tokens and drop the incoming preview. OS-random
    /// tokens are handed over once, so a collision indicates an error.
    /// Replacing the original would invalidate a URL already sent to a phone.
    ///
    /// Windows belong to the store, avoiding same-typed duration arguments
    /// that could be swapped. This and [`Self::put_for_session`] are
    /// test-only wrappers over `insert`. Production inserts only through
    /// the descriptor receiver, as with [`HeldPreview::new`].
    #[cfg(feature = "testing")]
    pub fn put(&self, token: &str, preview: HeldPreview) -> bool {
        self.insert(None, token, preview)
    }

    /// Remove the session's previous token only after accepting the new
    /// unique token. A collision must not invalidate its current preview.
    /// This insertion wrapper is test-only like [`Self::put`].
    #[cfg(feature = "testing")]
    pub fn put_for_session(&self, session: &str, token: &str, preview: HeldPreview) -> bool {
        self.insert(Some(session), token, preview)
    }

    fn insert(&self, session: Option<&str>, token: &str, preview: HeldPreview) -> bool {
        let now = self.clock.now();
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        state.drop_expired(now);
        if state.by_token.contains_key(token) {
            return false;
        }
        if let Some(session) = session {
            if let Some(retired) = state.live.insert(session.to_string(), token.to_string()) {
                state.by_token.remove(&retired);
            }
        }
        state.by_token.insert(
            token.to_string(),
            Entry {
                preview,
                idle_until: now + self.windows.idle,
                dies_at: now + self.windows.max,
                session: session.map(str::to_string),
            },
        );
        true
    }

    /// Clone the held preview instead of consuming it so reloads and PDF
    /// range requests can redeem repeatedly with independent read offsets.
    /// A request indicates continued use, so refresh only the idle deadline.
    /// Keep the mint-time lifetime limit fixed to prevent indefinite renewal.
    pub fn redeem(&self, token: &str) -> Option<HeldPreview> {
        let now = self.clock.now();
        let mut state = self.state.lock().ok()?;
        state.drop_expired(now);
        let entry = state.by_token.get_mut(token)?;
        // Keep the absolute lifetime fixed even while the idle deadline renews.
        entry.idle_until = now + self.windows.idle;
        Some(entry.preview.clone())
    }

    pub fn sweep(&self) {
        let now = self.clock.now();
        if let Ok(mut state) = self.state.lock() {
            state.drop_expired(now);
        }
    }

    pub fn held(&self) -> usize {
        let now = self.clock.now();
        let Ok(mut state) = self.state.lock() else {
            return 0;
        };
        state.drop_expired(now);
        state.by_token.len()
    }
}

impl State {
    /// Expire at either deadline, including exact equality. Release the
    /// store's descriptor reference and any current session binding.
    fn drop_expired(&mut self, now: Instant) {
        let expired: Vec<String> = self
            .by_token
            .iter()
            .filter(|(_, e)| e.idle_until <= now || e.dies_at <= now)
            .map(|(token, _)| token.clone())
            .collect();
        for token in expired {
            if let Some(entry) = self.by_token.remove(&token) {
                // Do not remove a session binding that now names a newer token.
                if let Some(session) = entry.session {
                    if self.live.get(&session).is_some_and(|live| *live == token) {
                        self.live.remove(&session);
                    }
                }
            }
        }
    }
}

/// Replace leftover socket files so an unclean stop does not prevent
/// restart. After bind, widen group access before accepting: the unit's
/// `UMask=0077` would otherwise exclude the operator-run control plane.
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    crate::app::widen_socket_to_link_group(path, "preview-handoff");
    Ok(listener)
}

/// Run each handoff in its own task with a per-connection deadline so a
/// stalled sender cannot delay other connections. Keep sweeping inside
/// the listener task so aborting it also stops its sweep and releases
/// that store reference. Both `accept` and `tick` are cancel-safe in
/// this select.
pub async fn serve(listener: UnixListener, store: TokenStore) {
    let mut sweep = tokio::time::interval(SWEEP_INTERVAL);
    // Consume the immediate first tick before entries have been inserted.
    sweep.tick().await;
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let store = store.clone();
                    tokio::spawn(async move { receive_one(stream, &store).await });
                }
                Err(err) => {
                    // Pause after accept failures such as descriptor exhaustion to avoid
                    // a busy loop while resources are unavailable.
                    tracing::warn!(error = %err, "could not accept a preview handoff");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            },
            _ = sweep.tick() => store.sweep(),
        }
    }
}

/// Own all received descriptors so early returns close them.
async fn receive_one(stream: UnixStream, store: &TokenStore) {
    let received = match tokio::time::timeout(HANDOFF_DEADLINE, recv_once(&stream)).await {
        Ok(Ok(received)) => received,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "a preview handoff could not be read");
            return;
        }
        Err(_) => {
            tracing::warn!("a preview handoff connection sent nothing and was dropped");
            return;
        }
    };
    let Received { header, mut fds } = received;

    // Require exactly one descriptor. Both missing and extra descriptors
    // are protocol errors. Owned descriptors close on either error path.
    let fd = match (fds.len(), fds.pop()) {
        (1, Some(fd)) => fd,
        (n, _) => {
            tracing::warn!(
                descriptors = n,
                "a preview handoff carried other than one descriptor"
            );
            return;
        }
    };

    let header: PreviewHeader = match serde_json::from_slice(&header) {
        Ok(header) => header,
        Err(err) => {
            tracing::warn!(error = %err, "a preview handoff header could not be read");
            return;
        }
    };
    if header.token.is_empty() {
        // An empty token cannot be redeemed, so retaining its descriptor would leak it.
        tracing::warn!("a preview handoff named no token; its descriptor was dropped");
        return;
    }

    // Reject unsupported kinds before insertion, or an unservable preview
    // could replace the session's valid token. The sender checks PDF bytes.
    // This daemon only permits the `application/pdf` response type.
    if header.kind != PREVIEW_KIND_PDF {
        tracing::warn!(
            kind = %header.kind,
            "a preview handoff named a kind other than pdf; its descriptor was dropped"
        );
        return;
    }

    // Enforce the limit at the receiver too. Any process in `tunel-link`
    // can connect to this mode-0660 socket and supply its own header length.
    if header.len > PREVIEW_MAX_BYTES {
        tracing::warn!(
            len = header.len,
            ceiling = PREVIEW_MAX_BYTES,
            "a preview handoff claimed more than the ceiling; its descriptor was dropped"
        );
        return;
    }

    let file = File::from(fd);

    // Check regular-file status on the received descriptor, independently
    // of header length. Character devices such as `/dev/zero`, FIFOs and
    // sockets cannot be treated as finite files. Use kernel metadata
    // rather than trusting the header.
    match file.metadata() {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            tracing::warn!(
                "a preview handoff carried something that is not a regular file; \
                 its descriptor was dropped"
            );
            return;
        }
        Err(err) => {
            tracing::warn!(error = %err, "a preview handoff's descriptor could not be stat'd");
            return;
        }
    }

    // Keep production construction inside the checked descriptor receiver.
    // The public `HeldPreview::new` constructor is test-only.
    let preview = HeldPreview {
        file: Arc::new(file),
        kind: header.kind,
        len: header.len,
    };
    // Replace the session's previous token when named. Accept headers from
    // senders that omit the session field, omitting only the replacement rule.
    let placed = if header.session.is_empty() {
        store.insert(None, &header.token, preview)
    } else {
        store.insert(Some(&header.session), &header.token, preview)
    };
    if !placed {
        tracing::warn!("a preview handoff named a token already held; the newcomer was dropped");
    }
}

struct Received {
    header: Vec<u8>,
    fds: Vec<OwnedFd>,
}

/// The receiver uses readiness instead of `spawn_blocking`: silent
/// group-reachable peers must not exhaust the bounded blocking-thread pool and
/// stall other daemon work. Readiness retains a task but no blocked thread.
async fn recv_once(stream: &UnixStream) -> io::Result<Received> {
    stream
        .async_io(Interest::READABLE, || recvmsg_with_fds(stream.as_raw_fd()))
        .await
}

/// Receive header bytes and ancillary data together into fixed buffers.
/// A buffered reader would silently discard descriptors.
///
/// Retry `EINTR`: no data or descriptors were consumed, and disconnecting
/// would lose a handoff the sender considered sent. On `MSG_CTRUNC`,
/// first own every delivered descriptor, then return an error so all
/// installed descriptors close even when ancillary data was truncated.
fn recvmsg_with_fds(fd: RawFd) -> io::Result<Received> {
    let mut buf = [0u8; MAX_HEADER_BYTES];
    let mut cmsg = OneFdCmsg([0u8; ONE_FD_CMSG_BYTES]);
    let control_len = one_fd_cmsg_space()?;

    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast::<libc::c_void>(),
        iov_len: buf.len(),
    };
    // SAFETY: `msghdr` is a plain C struct with padding the kernel reads;
    // zeroing it is how it is initialised, and every field this call depends
    // on is assigned immediately below.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg.0.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = control_len as _;

    let bytes = loop {
        // SAFETY: `fd` is the descriptor of a socket owned by the caller for
        // the duration of this call; `msg` points at an iovec and a control
        // buffer that both live on this stack frame and outlive the call.
        // MSG_CMSG_CLOEXEC: a descriptor received here must not survive into
        // anything this daemon executes later.
        let n = unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n >= 0 {
            break n as usize;
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    };

    // Own descriptors before validation so every error path closes them.
    // SAFETY: A successful `recvmsg` filled `msg`, and its control buffer
    // remains alive and unmodified.
    let fds = unsafe { take_scm_rights(&msg) };

    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(io::Error::other(
            "a preview handoff carried more ancillary data than one descriptor",
        ));
    }
    Ok(Received {
        header: buf[..bytes].to_vec(),
        fds,
    })
}

const SIZE_OF_FD: usize = size_of::<libc::c_int>();

/// The buffer size allows space beyond Linux's 24-byte
/// `CMSG_SPACE(sizeof(int))` on 64-bit systems. The size helper refuses any
/// platform's larger result rather than overflowing the buffer.
const ONE_FD_CMSG_BYTES: usize = 64;

/// Align the ancillary buffer for `cmsghdr`. A byte array alone has
/// byte alignment, making dereferencing `CMSG_FIRSTHDR` undefined on
/// platforms requiring aligned headers.
#[repr(C, align(8))]
struct OneFdCmsg([u8; ONE_FD_CMSG_BYTES]);

const _: () = assert!(std::mem::align_of::<libc::cmsghdr>() <= 8);

/// Refuse if the platform's ancillary space exceeds the fixed buffer.
fn one_fd_cmsg_space() -> io::Result<usize> {
    // SAFETY: `CMSG_SPACE` is const arithmetic over its argument — it reads no
    // memory and dereferences nothing. It is `unsafe` only because libc emits
    // the whole `CMSG_*` family that way, most of which does take pointers.
    let space = unsafe { libc::CMSG_SPACE(SIZE_OF_FD as libc::c_uint) } as usize;
    if space > ONE_FD_CMSG_BYTES {
        return Err(io::Error::other(
            "ancillary space for one descriptor does not fit the fixed buffer",
        ));
    }
    Ok(space)
}

/// Convert every installed raw descriptor to [`OwnedFd`] so dropping the
/// result closes descriptors rather than leaking them.
///
/// # Safety
///
/// The message must come from a successful `recvmsg`, with its control
/// buffer still alive and unmodified. Call once per message to avoid
/// creating multiple owners for the same descriptors.
unsafe fn take_scm_rights(msg: &libc::msghdr) -> Vec<OwnedFd> {
    let mut fds = Vec::new();
    let mut hdr = libc::CMSG_FIRSTHDR(msg);
    while !hdr.is_null() {
        if (*hdr).cmsg_level == libc::SOL_SOCKET && (*hdr).cmsg_type == libc::SCM_RIGHTS {
            let payload = ((*hdr).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize);
            let data = libc::CMSG_DATA(hdr);
            for i in 0..(payload / SIZE_OF_FD) {
                // Copy bytes instead of dereferencing a potentially unaligned
                // `c_int` pointer in the ancillary payload.
                let mut raw: libc::c_int = 0;
                std::ptr::copy_nonoverlapping(
                    data.add(i * SIZE_OF_FD),
                    std::ptr::addr_of_mut!(raw).cast::<u8>(),
                    SIZE_OF_FD,
                );
                fds.push(OwnedFd::from_raw_fd(raw));
            }
        }
        hdr = libc::CMSG_NXTHDR(msg, hdr);
    }
    fds
}
