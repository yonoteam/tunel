//! The receiving end of the descriptor handoff.
//!
//! This daemon runs as its own system user with `ProtectHome=true`, so it
//! cannot open a resident's file at all — the operator's home directory is not
//! in its filesystem view. A file it serves as a preview therefore arrives
//! already open, as a descriptor passed by `tunel-cp` over a socket kept for
//! exactly this. See [`proto::preview`] for why that socket is not `cp.sock`.
//!
//! Three things here are load-bearing.
//!
//! **The header is parsed out of one `recvmsg`'s buffer, never through a
//! `BufReader`.** `SCM_RIGHTS` delivery is pinned to the single `recvmsg` that
//! consumes the message's bytes. A buffered reader issues its own larger read,
//! takes the bytes into a buffer of its own, and discards the ancillary data
//! that came with them; the descriptor is then gone with no error anywhere.
//! That is the whole reason this socket exists, so the read here is one
//! `recvmsg` into a fixed buffer and the header is deserialized from the bytes
//! that call returned.
//!
//! **Every descriptor that arrives is owned before anything is decided about
//! it.** The received raw file descriptors are turned into [`OwnedFd`] as the
//! first thing after the `recvmsg` returns, so every path out of
//! `receive_one` — a header that does not parse, a header naming no token, a
//! message carrying two descriptors — closes what it does not keep. A
//! descriptor nothing can redeem is a leak with no upside.
//!
//! **The read is bounded by the length the header named.** The sender measured
//! that length when it verified the file, and the file may grow afterwards; a
//! resident writing to its own working directory is the ordinary case, not an
//! attack. [`HeldPreview::into_reader`] and [`HeldPreview::into_reader_at`]
//! are the only ways to the bytes and both apply the bound — the second
//! clamps the offset and the count it is given, so serving a `Range` is not a
//! second way past the ceiling — and a route therefore cannot serve past it by
//! forgetting to.
//!
//! **But the length is checked here, not merely applied.** A bound taken from
//! the header bounds a read by whatever the sender chose, and this socket is
//! 0660 group `tunel-link` — the same group that makes the updater's staging
//! socket reachable by a resident on purpose — so the sender is not
//! necessarily `tunel-cp`. `receive_one` refuses a header claiming more than
//! [`proto::preview::PREVIEW_MAX_BYTES`], and refuses a descriptor that is not
//! a regular file: a character device or a FIFO has no end, so a header's
//! length would be the only thing bounding a read of one. The two checks are
//! independent, and neither covers the other — a `/dev/zero` handoff claiming
//! a length under the ceiling passes the first and is stopped by the second.
//!
//! **A token is redeemable more than once inside its window, and worthless
//! outside it.** A reload is a second GET and a PDF viewer pages a document by
//! byte range, so a token spent by its first request renders as a blank frame.
//! What that costs is stated on [`HeldPreview`]: every redemption is a reader
//! of its own, positioned independently, because two readers sharing one file
//! offset each see half a document.
//!
//! **The window is two windows**: [`PREVIEW_IDLE`], refreshed by every
//! successful redemption, under [`PREVIEW_MAX_LIFETIME`], which is measured
//! from the mint and never moves. A document being read stays readable; a
//! token nobody is using stops being one; and neither can be kept alive
//! forever by whoever holds it. Both are measured against a [`Clock`] a test
//! can move, rather than slept out — the constants those tests assert are
//! these, not copies.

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

/// The most a header may be, and the size of the buffer one `recvmsg` reads
/// into.
///
/// A header is three short fields, so this is generous by two orders of
/// magnitude. It is a ceiling rather than a guess because the read cannot be
/// continued: the descriptor rides the first `recvmsg`, and a second one would
/// be a different message with no ancillary data. So a header that does not
/// fit is refused with its descriptor rather than half-parsed.
pub const MAX_HEADER_BYTES: usize = 4096;

/// How long a connection has to send its one message.
///
/// A peer that connects and then says nothing holds a task and a descriptor,
/// and this socket is group-reachable rather than private to one process. The
/// budget is wall-clock and generous: the sender writes one small message
/// immediately after connecting, or it is not the sender.
const HANDOFF_DEADLINE: Duration = Duration::from_secs(10);

/// How long a token survives without being asked for.
///
/// Refreshed by every successful redemption, so a document being read stays
/// readable for as long as it is being read.
///
/// **What these two constants do and do not bound, because the obvious reading
/// is wrong.** The window does not bound an unauthorized reader. The token
/// rides the Noise session to the phone, the route sits behind the only public
/// port, every reachable peer is enrolled, and an enrolled peer already holds
/// read over every resident's files as well as launch, stop, forget and
/// deploy — so a stolen token is a strict subset of what its only possible
/// thief already has. What a window really bounds is two much smaller things:
/// a URL persisting in the phone's own state past when the operator meant it
/// to, and the descriptor this daemon pins for each live token. Only the
/// second scales with the constant, and it is the **cap** that bounds it,
/// because nothing can guess a token in order to refresh it.
///
/// Which is why this is not sixty seconds. A minute breaks real uses silently:
/// a PDF paged by `Range` over several minutes, and an iOS web view evicted
/// across a lock and unlock. With no `preview_refused` on the wire, each of
/// those reads to the operator as a broken app rather than as an expiry.
pub const PREVIEW_IDLE: Duration = Duration::from_secs(120);

/// The longest a token can live, counted from the mint and never refreshed.
///
/// This is the bound that holds. [`PREVIEW_IDLE`] can be pushed out
/// indefinitely by whoever holds the token, which is the point of it — but a
/// descriptor pinned for as long as somebody keeps asking is a descriptor with
/// no ceiling, and the operator who tapped a file an hour ago did not mean to
/// leave a URL live. Past this a phone re-taps the file and is minted another.
pub const PREVIEW_MAX_LIFETIME: Duration = Duration::from_secs(600);

/// How often the listener lets go of what has expired.
///
/// Expiry is checked on every `put` and every `redeem` as well, which is what
/// makes a stale token worthless the instant it is asked for. This is about
/// the descriptor rather than the answer: without it, the last preview nobody
/// reloaded and nothing displaced stays an open file until the daemon
/// restarts.
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// One file, open, waiting to be served.
///
/// **Cheap to clone, and every clone is the same open file.** A token is
/// redeemable more than once inside its window, so the store hands out a clone
/// per redemption rather than taking the entry away. What that costs is the
/// property this type has to keep in exchange: two clones must never share a
/// file offset, because two readers of one offset each see half a document and
/// neither can say why. So the bytes are read positionally — see
/// [`PreviewBytes`] — and nothing here ever moves the offset the descriptor
/// arrived with.
#[derive(Debug, Clone)]
pub struct HeldPreview {
    file: Arc<File>,
    kind: String,
    len: u64,
}

impl HeldPreview {
    /// A descriptor that has arrived, with what the header beside it said.
    ///
    /// Nothing is asked of the file here, and nothing can be: this daemon
    /// cannot see the path it came from, and the questions that decide whether
    /// it may be served at all were answered by the sender against the open
    /// descriptor before it crossed. `len` is that sender's answer and is a
    /// bound on the read, not a label on it.
    ///
    /// **Test-only.** The fields are private to this module and `receive_one`
    /// builds one directly, so in a production build this type can be made
    /// only by the code that read a descriptor off the handoff socket. That is
    /// the receiving half of the rule `tunel-cp` keeps on the sending half,
    /// where the raw `SCM_RIGHTS` senders are gated the same way: what a route
    /// serves is a file some other process opened, verified and handed over,
    /// and nothing in either daemon can put a file of its own choosing in that
    /// position.
    #[cfg(feature = "testing")]
    pub fn new(file: File, kind: impl Into<String>, len: u64) -> Self {
        Self {
            file: Arc::new(file),
            kind: kind.into(),
            len,
        }
    }

    /// What it is to be served as. `pdf` for everything the handoff socket
    /// lets into the store. The route still maps the word to a media type and
    /// refuses any other.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// How many bytes may be read from it: the length the sender verified,
    /// **a bound on the read and not a label on it**. See
    /// [`Self::into_reader`].
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the held length is zero. The sender refuses an empty file,
    /// which carries no PDF signature, so this is a question about the bound
    /// and not a state a correct handoff produces.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes to serve: the descriptor that was verified, stopped at the
    /// length that was verified with it.
    ///
    /// The bound is applied here rather than left to the caller, because a
    /// caller that forgets produces no error at all — just a larger response
    /// than the number beside it claims.
    pub fn into_reader(self) -> PreviewBytes {
        let len = self.len;
        self.into_reader_at(0, len)
    }

    /// The bytes of one byte range: at most `want` bytes starting at `start`,
    /// stopped at the length that was verified.
    ///
    /// This exists because a viewer pages a PDF by `Range` and a reader that
    /// can only start at zero would have to be handed the whole document for
    /// every page of it. What it must not become is a second way past the
    /// ceiling: both arguments are **clamped here**, so a range naming a start
    /// beyond the file yields a reader of no bytes and a range naming more
    /// than is left yields exactly what is left. A caller that computed its
    /// own bound and got it wrong therefore still cannot read past the
    /// length — the same reason [`Self::into_reader`] applies the bound rather
    /// than leaving it to whoever calls it, and `into_reader` is now this
    /// function with the whole file as its range.
    ///
    /// It does not decide what a range *means*: an unsatisfiable range is an
    /// HTTP answer (416), not a reader of no bytes, and that distinction
    /// belongs to the route. This clamp is the floor under that decision, not
    /// a replacement for it.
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

/// One redemption's bytes: the held descriptor, read positionally, stopped at
/// the length the sender verified.
///
/// Positional rather than sequential, and that is the whole design. A second
/// GET — a reload, or a viewer asking for a later byte range — gets its own
/// `PreviewBytes` over the same open file, and `read_at` carries its own
/// offset rather than the file's, so two requests in flight together cannot
/// each be served the half of the document the other did not read.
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

/// The clock a token's window is measured against.
///
/// Injected rather than read from [`Instant::now`] where it is used, because
/// expiry is the one property here that cannot honestly be tested by waiting:
/// a test that slept out a real window would either take the window's length
/// or measure a shorter window than the one that ships, and a shorter one is
/// not the thing that ships.
///
/// Production calls [`Clock::system`] and nothing else. [`Clock::new`] is an
/// injection point rather than a mode — a daemon that carried a "manual" state
/// it never enters would be a daemon whose clock can be stopped.
#[derive(Clone)]
pub struct Clock(Arc<dyn Fn() -> Instant + Send + Sync>);

impl Clock {
    /// The wall this daemon actually runs against.
    pub fn system() -> Self {
        Self(Arc::new(Instant::now))
    }

    /// A clock that answers whatever `now` answers.
    ///
    /// **Test-only**, so that "production calls `Clock::system` and nothing
    /// else" is enforced rather than asserted: a clock that can be stopped is
    /// a token that never expires, and this is the only thing that could stop
    /// one.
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

/// The previews handed over, and the tokens that redeem them.
///
/// Cheap to clone; every clone is the same store. The lock is held only across
/// a map operation, never across an await or a read of a file.
///
/// Two rules live here rather than in whatever route serves a preview, because
/// a route that had to remember them would eventually forget one:
///
/// * **A token is redeemable until it expires, not until it is used.** See the
///   module doc.
/// * **A session has one live token.** A second mint from the same phone
///   retires the first, and retiring it closes the file it named — a store
///   that only forgot the name would hold one open descriptor per preview the
///   operator ever tapped.
#[derive(Clone, Default)]
pub struct TokenStore {
    clock: Clock,
    windows: Windows,
    state: Arc<Mutex<State>>,
}

/// The two windows this store measures a token's life against.
///
/// A field rather than the constants read at each use, for one reason and no
/// other: a walkthrough story has to watch a token stop working, and the
/// windows that ship are minutes long for reasons stated on
/// [`PREVIEW_IDLE`] — shortening *those* so a test can finish would mean the
/// tests measure a window the server does not have. So the constants stay what
/// they are and a harness may name a shorter pair; see
/// `Config::preview_expiry_ms`, which is the only thing in either daemon that
/// ever does.
///
/// Not public, and not two parameters on `put`: what a caller may choose is one
/// duration for both (`Self::of`), because two `Duration`s of the same type at
/// a call site are two arguments that can be swapped for a store that expires
/// nothing.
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
    /// Both windows set to the same span, which is what "this token stops
    /// working in `d`" means when the difference between idle and cap is not
    /// the thing under test.
    fn of(d: Duration) -> Self {
        Self { idle: d, max: d }
    }
}

#[derive(Default)]
struct State {
    by_token: HashMap<String, Entry>,
    /// Each session's one live token.
    live: HashMap<String, String>,
}

struct Entry {
    preview: HeldPreview,
    /// When it dies if nobody asks for it again. Moved forward by every
    /// successful redemption.
    idle_until: Instant,
    /// When it dies whatever happens. Set at the mint and never moved: a token
    /// that could extend this by being asked for would have no ceiling at all.
    dies_at: Instant,
    /// The session this token belongs to, so that expiring it also clears the
    /// binding naming it. `None` for a handoff that named no session.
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

    /// A store whose tokens die `expiry` after they are minted, whether or not
    /// anything is asking for them.
    ///
    /// For a harness that has to watch a token stop working inside a test's
    /// timeout — `Config::preview_expiry_ms` is the only caller, and it is
    /// absent from every config either installer writes. A server built the
    /// ordinary way and configured the ordinary way is
    /// [`Self::new`]'s: the shipped windows, from constants nothing can move.
    pub fn expiring_in(clock: impl Into<Clock>, expiry: Duration) -> Self {
        Self {
            clock: clock.into(),
            windows: Windows::of(expiry),
            state: Arc::default(),
        }
    }

    /// Leaves a preview to be redeemed under `token` for `window`, belonging
    /// to no session.
    ///
    /// The session-less form is what a handoff naming no session takes: the
    /// header field is additive, so a sender that predates it is still
    /// understood, and what it loses is only the retirement rule.
    ///
    /// `false` if the token is already held, in which case the newcomer is
    /// dropped — and, being the last owner of its [`File`], closed. The first
    /// arrival wins deliberately: a token is 32 bytes of OS randomness handed
    /// over once, so a second under the same name is something having gone
    /// wrong, and displacing the preview a phone already holds a URL for would
    /// turn that into a broken screen.
    ///
    /// The two windows are not parameters. There is one set of them, they are
    /// reasoned about where they are declared, and two `Duration`s of the same
    /// type at a call site are two arguments that can be swapped for a store
    /// that expires nothing.
    ///
    /// **Test-only**, with [`Self::put_for_session`]: both are thin wrappers
    /// over the private `insert` that `receive_one` calls, so a production
    /// build has no way to write to this store except by reading a descriptor
    /// off the handoff socket. See [`HeldPreview::new`].
    #[cfg(feature = "testing")]
    pub fn put(&self, token: &str, preview: HeldPreview) -> bool {
        self.insert(None, token, preview)
    }

    /// The same, for a preview belonging to `session` — which retires whatever
    /// that session's previous token was, closing its descriptor.
    ///
    /// A colliding token is refused *before* anything is retired: the session's
    /// live preview is not destroyed on account of a handoff that was not
    /// accepted.
    ///
    /// Test-only, for [`Self::put`]'s reason.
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

    /// The preview a token names, if it names one that has not expired — and
    /// the thing that keeps it alive.
    ///
    /// **Borrows rather than takes.** A reload is a second GET, and a viewer
    /// paging a PDF by byte range asks many times for one document; a token
    /// spent by its first request answers every one after it with nothing.
    /// What is handed back is a second reader of the same open file, with an
    /// offset of its own.
    ///
    /// **A successful redemption refreshes [`PREVIEW_IDLE`] and nothing else.**
    /// Being asked for is the only evidence this daemon has that a document is
    /// still on a screen, so it is what the idle window is measured from;
    /// [`PREVIEW_MAX_LIFETIME`] is deliberately out of reach of that, or a
    /// token would live for as long as anything kept asking.
    pub fn redeem(&self, token: &str) -> Option<HeldPreview> {
        let now = self.clock.now();
        let mut state = self.state.lock().ok()?;
        state.drop_expired(now);
        let entry = state.by_token.get_mut(token)?;
        // The idle window moves, the cap does not. Refreshing both would make
        // a token immortal in exactly the case that matters — a screen that
        // keeps asking — and the cap is the only one of the two that bounds
        // anything an adversary does not control.
        entry.idle_until = now + self.windows.idle;
        Some(entry.preview.clone())
    }

    /// Lets go of everything whose window has closed.
    pub fn sweep(&self) {
        let now = self.clock.now();
        if let Ok(mut state) = self.state.lock() {
            state.drop_expired(now);
        }
    }

    /// How many previews are held and still redeemable.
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
    /// Drops every entry whose window has closed, which closes its descriptor,
    /// and clears any session binding that named one.
    ///
    /// A window is closed *at* the instant it names: a token idle for exactly
    /// [`PREVIEW_IDLE`] is worth nothing, rather than worth one last request.
    /// Either window closing is enough.
    fn drop_expired(&mut self, now: Instant) {
        let expired: Vec<String> = self
            .by_token
            .iter()
            .filter(|(_, e)| e.idle_until <= now || e.dies_at <= now)
            .map(|(token, _)| token.clone())
            .collect();
        for token in expired {
            if let Some(entry) = self.by_token.remove(&token) {
                // Only if it is still the session's live token: a retired one
                // whose session has since minted another must not take the
                // newcomer's binding with it.
                if let Some(session) = entry.session {
                    if self.live.get(&session).is_some_and(|live| *live == token) {
                        self.live.remove(&session);
                    }
                }
            }
        }
    }
}

/// Binds the handoff socket and makes it reachable by the control plane.
///
/// A stale socket file from an unclean stop is replaced: a daemon that
/// refused to start because its own leftover socket was in the way would need
/// a hand after every crash.
///
/// The widening happens here, immediately after bind and before anything can
/// accept on it, for the reason it happens for `cp.sock`: an `AF_UNIX` socket
/// is created with the process umask, this daemon runs under `UMask=0077`,
/// and 0600 has no group bits at all — `tunel-cp` runs as the operator, not
/// as this user, and could never connect.
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    crate::app::widen_socket_to_link_group(path, "preview-handoff");
    Ok(listener)
}

/// Accepts handoffs until the listener dies, letting go of expired previews
/// as it goes.
///
/// One message per connection, each handled on its own task: a peer that
/// connects and stalls must not delay the next handoff, and the deadline that
/// bounds it is per-connection.
///
/// The sweep shares this task rather than taking one of its own, so that
/// whatever aborts the listener stops the sweep with it — a separately spawned
/// loop would outlive that and go on holding a store nothing is serving from.
/// Both branches are cancel-safe: `accept` and `tick` are the two this
/// `select!` is allowed to drop unfinished.
pub async fn serve(listener: UnixListener, store: TokenStore) {
    let mut sweep = tokio::time::interval(SWEEP_INTERVAL);
    // The first tick is immediate and would sweep a store nothing has put
    // anything in yet.
    sweep.tick().await;
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let store = store.clone();
                    tokio::spawn(async move { receive_one(stream, &store).await });
                }
                Err(err) => {
                    // Descriptor exhaustion and the like are transient and would
                    // otherwise spin this loop at full speed, turning a shortage
                    // into a busy daemon that cannot recover from it.
                    tracing::warn!(error = %err, "could not accept a preview handoff");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            },
            _ = sweep.tick() => store.sweep(),
        }
    }
}

/// Reads one message and leaves what it describes in the store.
///
/// Every early return here drops owned descriptors, which closes them.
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

    // Zero descriptors: a header describing bytes that did not come, which
    // would become a token resolving to nothing. More than one: not a message
    // this sender writes. Both leave here with every descriptor closed.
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
        // An empty token redeems nothing, exactly as an absent one does, so
        // the descriptor beside it can never be asked for again.
        tracing::warn!("a preview handoff named no token; its descriptor was dropped");
        return;
    }

    // A PDF is the only kind this daemon serves, and the kind is refused HERE
    // rather than only at the route: this socket is reachable by a resident on
    // purpose, and a token minted for a kind nothing serves would still retire
    // the session's live one. Whether the bytes really are a PDF was the
    // sender's question, asked of the file; what this side decides is that it
    // will only ever label a response `application/pdf`.
    if header.kind != PREVIEW_KIND_PDF {
        tracing::warn!(
            kind = %header.kind,
            "a preview handoff named a kind other than pdf; its descriptor was dropped"
        );
        return;
    }

    // The ceiling is checked HERE, by the receiver, and not only by the sender
    // that meant well. This socket is 0660 group `tunel-link` — the same group
    // that makes the updater's staging socket reachable by a resident on
    // purpose — so anything in that group can connect and write its own
    // header. A receiver that took the number on trust would size a read by it.
    if header.len > PREVIEW_MAX_BYTES {
        tracing::warn!(
            len = header.len,
            ceiling = PREVIEW_MAX_BYTES,
            "a preview handoff claimed more than the ceiling; its descriptor was dropped"
        );
        return;
    }

    // Owned before it is judged, as everything here is: `File::from` takes the
    // descriptor, so every path below this line closes it.
    let file = File::from(fd);

    // And the *nature* of the descriptor is checked too, not just the number
    // beside it. A character device, a FIFO or a socket has no end: `/dev/zero`
    // answers every read of it in full, forever, so the only thing bounding
    // that read would be the length the sender chose — which on a
    // group-reachable socket is not a bound at all. `is_file` is `S_ISREG` on
    // the descriptor that actually arrived, asked of the kernel rather than
    // inferred from anything in the header.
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

    // Built here rather than through `HeldPreview::new`, which is gated: this
    // is the one place a preview enters the store, and it is inside the module
    // that owns the fields.
    let preview = HeldPreview {
        file: Arc::new(file),
        kind: header.kind,
        len: header.len,
    };
    // The session is what owns the token: a second handoff naming it retires
    // whatever it had before. A header naming none is still understood — the
    // field is additive on a link that is deliberately lenient about fields it
    // does not know — and what it gives up is only that retirement.
    let placed = if header.session.is_empty() {
        store.insert(None, &header.token, preview)
    } else {
        store.insert(Some(&header.session), &header.token, preview)
    };
    if !placed {
        tracing::warn!("a preview handoff named a token already held; the newcomer was dropped");
    }
}

/// What one `recvmsg` returned.
struct Received {
    header: Vec<u8>,
    fds: Vec<OwnedFd>,
}

/// Waits for the connection to be readable and does exactly one `recvmsg`.
///
/// Readiness-based rather than on a blocking thread. A `recvmsg` moved to
/// `spawn_blocking` pins one of a bounded pool of threads for as long as the
/// peer stays silent, and this socket is reachable by any process in the link
/// group — enough idle connections would exhaust that pool and take the
/// daemon's other blocking work with it. Waiting on readiness costs a task
/// and no thread.
async fn recv_once(stream: &UnixStream) -> io::Result<Received> {
    stream
        .async_io(Interest::READABLE, || recvmsg_with_fds(stream.as_raw_fd()))
        .await
}

/// One `recvmsg` into a fixed buffer, with room for exactly one descriptor.
///
/// The header is whatever bytes that call returned. Nothing reads this socket
/// through a buffered reader, because the ancillary data is delivered with the
/// bytes of this one call and a buffer that swallowed them would drop the
/// descriptor silently.
///
/// Two failure modes are handled here rather than left to a caller:
///
/// * **`EINTR`** — a signal arriving before the kernel has delivered anything.
///   Nothing has been consumed and no descriptor has been installed, so the
///   call is simply retried. Returning the error instead would end the
///   connection and lose a descriptor the sender believes it handed over.
/// * **`MSG_CTRUNC`** — more ancillary data than one descriptor's worth was
///   sent, and the kernel delivered what fitted. The check happens *after*
///   the descriptors are taken into [`OwnedFd`]s, so whatever did fit is
///   closed by the error path rather than left installed in this process.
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

    // Taken before anything else is decided, so every path out of here closes
    // what it does not keep.
    // SAFETY: `msg` was just filled in by a successful `recvmsg`, and the
    // control buffer it points at is still alive and untouched.
    let fds = unsafe { take_scm_rights(&msg) };

    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        // `fds` drops on this return, closing whatever the kernel did install.
        return Err(io::Error::other(
            "a preview handoff carried more ancillary data than one descriptor",
        ));
    }
    Ok(Received {
        header: buf[..bytes].to_vec(),
        fds,
    })
}

/// The size of one file descriptor as the kernel passes it in an `SCM_RIGHTS`
/// payload.
const SIZE_OF_FD: usize = size_of::<libc::c_int>();

/// The fixed ancillary buffer's size. `CMSG_SPACE(sizeof(int))` is 24 on
/// 64-bit Linux, so this is comfortably above it; [`one_fd_cmsg_space`]
/// refuses rather than overflowing if that ever stops being true.
const ONE_FD_CMSG_BYTES: usize = 64;

/// Ancillary space for exactly one descriptor, aligned for `struct cmsghdr`.
///
/// A bare `[u8; N]` is aligned to one byte, and `CMSG_FIRSTHDR` hands back a
/// pointer into it that is then read as a `cmsghdr` — on a misaligned buffer
/// that is undefined behaviour rather than a wrong answer, which is why the
/// alignment is stated here rather than hoped for.
#[repr(C, align(8))]
struct OneFdCmsg([u8; ONE_FD_CMSG_BYTES]);

const _: () = assert!(std::mem::align_of::<libc::cmsghdr>() <= 8);

/// `CMSG_SPACE(sizeof(int))`, refused rather than truncated if it does not fit
/// the fixed buffer.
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

/// Every descriptor an `SCM_RIGHTS` control message delivered, owned.
///
/// Owned rather than borrowed on purpose: a `RawFd` read out of a control
/// message is already installed in this process, and dropping it on the floor
/// leaks it. Turning each into an [`OwnedFd`] here means the caller closes
/// them by doing nothing.
///
/// # Safety
///
/// `msg` must be a `msghdr` that a successful `recvmsg` has just filled in,
/// whose control buffer is still alive and unmodified since. Calling this
/// twice on one message would install two owners of the same descriptors.
unsafe fn take_scm_rights(msg: &libc::msghdr) -> Vec<OwnedFd> {
    let mut fds = Vec::new();
    let mut hdr = libc::CMSG_FIRSTHDR(msg);
    while !hdr.is_null() {
        if (*hdr).cmsg_level == libc::SOL_SOCKET && (*hdr).cmsg_type == libc::SCM_RIGHTS {
            let payload = ((*hdr).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize);
            let data = libc::CMSG_DATA(hdr);
            for i in 0..(payload / SIZE_OF_FD) {
                // Copied out rather than read through a `*const c_int`: the
                // payload's alignment is the kernel's business, not this
                // reader's, and an unaligned copy costs nothing.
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
