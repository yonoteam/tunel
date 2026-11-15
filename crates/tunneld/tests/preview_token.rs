//! What a minted preview token is worth, and for how long.
//!
//! The store this measures is the redemption half of the capability a phone
//! puts in a URL. Three properties are load-bearing, and each of them is a
//! correction of something that was believed here first.
//!
//! **A token is redeemable more than once inside its window.** The first
//! version of the desk took the preview off it as it was handed out, on the
//! reasoning that two owners of one file offset is not a thing to make easy.
//! That reasoning is right about the *offset* and wrong about the *token*: a
//! reload is a second GET, and a PDF viewer pages a document by asking for
//! byte ranges, so a token spent by the first request renders as a blank
//! frame. What the store hands out is therefore a second reader of the same
//! open file, positioned independently — which is the offset problem solved
//! rather than avoided.
//!
//! **A window is measured, not slept out, and the numbers measured are the
//! ones that ship.** Expiry is injected as a clock so a test can move time
//! without either taking the window's real length or measuring a shorter
//! window than the one that ships. Both constants are read from the daemon
//! rather than repeated here: a test carrying its own copy of a window agrees
//! with itself and with nothing deployed.
//!
//! **Two windows, and each has an edge of its own.** A token dies when it has
//! been idle for `PREVIEW_IDLE`, or when `PREVIEW_MAX_LIFETIME` has passed
//! since it was minted, whichever comes first. Every successful redemption
//! refreshes the idle window, which is what lets a document be paged for as
//! long as it is being read; nothing refreshes the cap, which is what bounds
//! the descriptor the daemon pins for a live token — and the cap is the bound
//! that holds, because nothing can guess a token in order to keep it alive.
//!
//! **Retirement closes the descriptor.** One live token per session means the
//! previous one stops working; if its open file stayed on the desk, "retired"
//! would mean nothing but a name removed from a map. The socket-pair tests
//! below read that as an end-of-file, which is the only definite answer to
//! "was it closed?" available from outside the process that holds it.

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tunneld::preview::{Clock, HeldPreview, TokenStore, PREVIEW_IDLE, PREVIEW_MAX_LIFETIME};

// -------------------------------------------------------------- fixtures

/// A clock that stands still until a test moves it.
///
/// It lives here rather than in the daemon: nothing production has any use for
/// a clock that does not run, and `Clock::new` is the injection point that
/// makes one expressible without the daemon carrying a mode it never uses.
#[derive(Clone)]
struct TestClock(Arc<Mutex<Instant>>);

impl TestClock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Instant::now())))
    }

    fn advance(&self, by: Duration) {
        *self.0.lock().unwrap() += by;
    }
}

impl From<TestClock> for Clock {
    fn from(c: TestClock) -> Self {
        Clock::new(move || *c.0.lock().unwrap())
    }
}

fn clock() -> TestClock {
    TestClock::new()
}

/// A step short enough that a token redeemed on it is never idle, used to walk
/// one up to the cap. Derived from the idle window rather than written down,
/// so that shortening `PREVIEW_IDLE` cannot silently turn the cap tests into
/// tests of the idle window.
const KEPT_ALIVE_STEP: Duration = Duration::from_secs(PREVIEW_IDLE.as_secs() / 2);

/// The bytes every `held()` below is holding open.
const BYTES: &[u8] = b"<p>a preview</p>";

/// A directory that outlives the previews opened out of it.
fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// One open file of known bytes, as a handoff would have left it.
fn held(dir: &tempfile::TempDir, name: &str) -> HeldPreview {
    let path = dir.path().join(name);
    std::fs::write(&path, BYTES).unwrap();
    HeldPreview::new(File::open(&path).unwrap(), "pdf", BYTES.len() as u64)
}

/// A preview whose descriptor is one end of a socket pair, so a test can ask
/// whether the store still holds it: the surviving end reads end-of-file
/// exactly when every other copy is closed.
fn linked_held() -> (UnixStream, HeldPreview) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    ours.set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    let fd: OwnedFd = theirs.into();
    (ours, HeldPreview::new(File::from(fd), "pdf", 1))
}

/// Whether every copy of the far end is closed. `false` means somebody still
/// holds one — a read that would block rather than a read that ended.
fn far_end_closed(mut ours: UnixStream) -> bool {
    let mut buf = [0u8; 1];
    match ours.read(&mut buf) {
        Ok(0) => true,
        Ok(_) => false,
        Err(err) if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::TimedOut => {
            false
        }
        Err(err) => panic!("reading the surviving end: {err}"),
    }
}

/// Everything a redemption can be read as, in one call: a reader that starts
/// at the beginning of the file every time.
fn bytes_of(preview: HeldPreview) -> Vec<u8> {
    let mut got = Vec::new();
    preview.into_reader().read_to_end(&mut got).unwrap();
    got
}

// ----------------------------------------------------------------- tests

/// A reload is a second GET. A token spent by the first request makes a
/// reloaded preview a blank frame, and a PDF viewer that pages by byte range
/// would never get past its first request either.
///
/// The two redemptions are read to the end, not merely counted: a store that
/// handed back a second reader sharing the first one's file offset would
/// satisfy `is_some()` twice and answer the reload with nothing at all.
#[test]
fn a_token_is_redeemable_more_than_once_inside_its_window() {
    let dir = tempdir();
    let s = TokenStore::new(clock());
    s.put("t1", held(&dir, "a.pdf"));

    let first = s.redeem("t1").expect("the first request");
    let second = s.redeem("t1").expect("the second request — a reload");
    assert_eq!(bytes_of(first), BYTES);
    assert_eq!(
        bytes_of(second),
        BYTES,
        "the reload was served an empty body"
    );
}

/// **The idle edge.** A token nobody is using dies once it has gone
/// `PREVIEW_IDLE` unasked-for. The screen that was reading it has gone, and
/// what is left is a URL in the phone's own state and an open descriptor here.
#[test]
fn a_token_redeemed_once_and_then_left_dies_at_the_idle_window() {
    let dir = tempdir();
    let c = clock();
    let s = TokenStore::new(c.clone());
    s.put("t1", held(&dir, "a.pdf"));
    assert!(s.redeem("t1").is_some(), "it was dead on arrival");

    c.advance(PREVIEW_IDLE);
    assert!(
        s.redeem("t1").is_none(),
        "an idle token outlived its window"
    );
}

/// The other side of that edge: a token asked for a moment *before* the idle
/// window closes is still good. Without this, a store that expired everything
/// immediately would pass the test above.
#[test]
fn a_token_inside_the_idle_window_is_still_good() {
    let dir = tempdir();
    let c = clock();
    let s = TokenStore::new(c.clone());
    s.put("t1", held(&dir, "a.pdf"));

    c.advance(PREVIEW_IDLE - Duration::from_secs(1));
    assert!(s.redeem("t1").is_some());
}

/// **The refresh.** A document being read is a document being asked for, and
/// every successful redemption puts the idle window back. This is what lets a
/// PDF be paged by `Range` over minutes and an iOS web view come back from a
/// lock and unlock — with no `preview_refused` on the wire, a token that died
/// underneath either reads as a broken app rather than as an expiry.
///
/// The walk goes well past `PREVIEW_IDLE` in total, so an implementation that
/// never refreshes fails here rather than somewhere subtler.
#[test]
fn steady_redemption_keeps_a_token_alive_past_the_idle_window() {
    let dir = tempdir();
    let c = clock();
    let s = TokenStore::new(c.clone());
    s.put("t1", held(&dir, "a.pdf"));

    let mut elapsed = Duration::ZERO;
    while elapsed < PREVIEW_IDLE * 2 {
        c.advance(KEPT_ALIVE_STEP);
        elapsed += KEPT_ALIVE_STEP;
        assert!(
            s.redeem("t1").is_some(),
            "a token being read steadily died after {elapsed:?}, inside its lifetime"
        );
    }
}

/// **The cap edge, and the one that actually bounds anything.** Redemption
/// refreshes the idle window and nothing refreshes the cap, so a token cannot
/// be kept alive forever by being asked for. It is the cap that bounds the
/// descriptor this daemon pins for a live token — a forger cannot guess a
/// token in order to refresh it, so the idle window bounds nothing an
/// adversary controls.
#[test]
fn a_token_kept_alive_by_steady_redemption_still_dies_at_the_cap() {
    let dir = tempdir();
    let c = clock();
    let s = TokenStore::new(c.clone());
    s.put("t1", held(&dir, "a.pdf"));

    let mut elapsed = Duration::ZERO;
    while elapsed + KEPT_ALIVE_STEP < PREVIEW_MAX_LIFETIME {
        c.advance(KEPT_ALIVE_STEP);
        elapsed += KEPT_ALIVE_STEP;
        assert!(
            s.redeem("t1").is_some(),
            "a token being read steadily died after {elapsed:?}, before its cap"
        );
    }
    c.advance(PREVIEW_MAX_LIFETIME - elapsed);
    assert!(
        s.redeem("t1").is_none(),
        "a token was kept past its absolute lifetime by being asked for"
    );
}

/// A token that has expired is not merely unanswerable: its open file is let
/// go. Otherwise every preview a phone opened and never reloaded would be a
/// descriptor this daemon holds until it restarts.
#[test]
fn an_expired_token_lets_go_of_its_descriptor() {
    let c = clock();
    let s = TokenStore::new(c.clone());
    let (ours, preview) = linked_held();
    s.put("t1", preview);
    assert!(
        !far_end_closed(ours.try_clone().unwrap()),
        "held from the start"
    );

    c.advance(PREVIEW_MAX_LIFETIME);
    s.sweep();
    assert!(
        far_end_closed(ours),
        "an expired preview's descriptor is still open"
    );
}

/// One live token per session. A second preview from the same phone retires
/// the first, so the URL it was holding stops working.
#[test]
fn a_second_mint_from_one_session_retires_the_first() {
    let dir = tempdir();
    let s = TokenStore::new(clock());
    s.put_for_session("dev1", "t1", held(&dir, "a.pdf"));
    s.put_for_session("dev1", "t2", held(&dir, "b.pdf"));

    assert!(s.redeem("t1").is_none(), "the retired token still redeems");
    assert!(s.redeem("t2").is_some());
}

/// Retiring closes the descriptor the retired token named. A store that only
/// forgot the name would leak one open file per preview a phone ever asked
/// for.
#[test]
fn retiring_a_token_lets_go_of_its_descriptor() {
    let dir = tempdir();
    let s = TokenStore::new(clock());
    let (ours, first) = linked_held();
    s.put_for_session("dev1", "t1", first);
    s.put_for_session("dev1", "t2", held(&dir, "b.pdf"));

    assert!(
        far_end_closed(ours),
        "the retired preview's descriptor is still open"
    );
}

/// One session's mint says nothing about another's. Retirement is what a
/// phone does to its own previous token, not a way for one enrolled device to
/// cancel another's.
#[test]
fn a_mint_from_one_session_leaves_another_sessions_token_alone() {
    let dir = tempdir();
    let s = TokenStore::new(clock());
    s.put_for_session("dev1", "t1", held(&dir, "a.pdf"));
    s.put_for_session("dev2", "t2", held(&dir, "b.pdf"));

    assert!(s.redeem("t1").is_some());
    assert!(s.redeem("t2").is_some());
}

/// A token nobody minted redeems nothing. Stated because every other test
/// here asserts about a token that was put in: without this, a store whose
/// `redeem` answered `Some` for anything would pass most of them.
#[test]
fn a_token_nobody_minted_redeems_nothing() {
    let s = TokenStore::new(clock());
    assert!(s.redeem("t1").is_none());
}

/// The first arrival under a token wins. A token is 32 bytes of OS randomness
/// and is handed over once, so a second under the same name is something
/// having gone wrong — and displacing the preview a phone already holds a URL
/// for would turn that into a broken screen.
#[test]
fn a_second_preview_under_one_token_does_not_displace_the_first() {
    let dir = tempdir();
    let s = TokenStore::new(clock());
    std::fs::write(dir.path().join("first.pdf"), BYTES).unwrap();
    s.put(
        "t1",
        HeldPreview::new(
            File::open(dir.path().join("first.pdf")).unwrap(),
            "pdf",
            BYTES.len() as u64,
        ),
    );

    let newcomer = {
        let path = dir.path().join("second.pdf");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"different").unwrap();
        HeldPreview::new(File::open(&path).unwrap(), "pdf", 9)
    };
    assert!(!s.put("t1", newcomer), "the newcomer was accepted");

    let held = s.redeem("t1").expect("the first preview");
    assert_eq!(bytes_of(held), BYTES);
}

/// The offset entry point is not a second way past the ceiling.
///
/// `into_reader` applies the verified length because a caller that forgets
/// produces no error at all, just a longer response than the number beside it
/// claims. `into_reader_at` exists so a `Range` can be served without handing
/// the whole document over for every page of it, and it would undo that rule
/// exactly if it trusted the offset and the count it was given. So both are
/// clamped there, under whatever arithmetic a route did first.
///
/// The file on disk is deliberately **longer** than the length the preview was
/// built with: that is the real case — the sender measured a file a resident is
/// still writing to — and it is the only way to tell a clamp from an ordinary
/// short read at end-of-file.
#[test]
fn an_offset_reader_stops_at_the_verified_length() {
    let dir = tempdir();
    let path = dir.path().join("growing.pdf");
    std::fs::write(&path, b"0123456789ABCDEF").unwrap();
    // Verified at ten bytes; six more arrived afterwards.
    let short = || HeldPreview::new(File::open(&path).unwrap(), "pdf", 10);

    let mut got = Vec::new();
    short().into_reader_at(0, 10).read_to_end(&mut got).unwrap();
    assert_eq!(got, b"0123456789", "the whole verified length");

    got.clear();
    short().into_reader_at(4, 3).read_to_end(&mut got).unwrap();
    assert_eq!(got, b"456", "an interior window");

    // A count past the ceiling is cut to it, not served from the bytes that
    // arrived after the file was measured.
    got.clear();
    short()
        .into_reader_at(6, u64::MAX)
        .read_to_end(&mut got)
        .unwrap();
    assert_eq!(got, b"6789", "a count past the ceiling read past it");

    // An offset past the ceiling yields nothing, rather than seeking into the
    // bytes beyond it.
    got.clear();
    short().into_reader_at(10, 6).read_to_end(&mut got).unwrap();
    assert!(
        got.is_empty(),
        "an offset at the ceiling read past it: {got:?}"
    );

    got.clear();
    short()
        .into_reader_at(u64::MAX, u64::MAX)
        .read_to_end(&mut got)
        .unwrap();
    assert!(
        got.is_empty(),
        "an offset past the ceiling read past it: {got:?}"
    );

    // And `into_reader` is that function with the whole file as its range, so
    // the bound it has always applied is the same one.
    got.clear();
    short().into_reader().read_to_end(&mut got).unwrap();
    assert_eq!(got, b"0123456789");
}
