//! Preview tokens support repeated redemption for reloads and PDF range requests. Each
//! redemption returns an independently positioned reader. Expiry uses an injected clock and
//! the production `PREVIEW_IDLE` and `PREVIEW_MAX_LIFETIME` constants. Successful
//! redemption refreshes idle expiry but never the lifetime measured from minting, bounding
//! descriptor retention even for a client that keeps redeeming. A new token retires the
//! same session’s previous token and closes its descriptor. Socket-pair EOF checks detect
//! that closure.

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tunneld::preview::{Clock, HeldPreview, TokenStore, PREVIEW_IDLE, PREVIEW_MAX_LIFETIME};

/// Inject a manually advanced clock through `Clock::new`. Keep the frozen clock in test
/// code rather than adding a production mode.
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

/// Derive the redemption interval from `PREVIEW_IDLE` so lifetime-cap tests keep tokens
/// active even if the idle window is shortened.
const KEPT_ALIVE_STEP: Duration = Duration::from_secs(PREVIEW_IDLE.as_secs() / 2);

const BYTES: &[u8] = b"<p>a preview</p>";

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn held(dir: &tempfile::TempDir, name: &str) -> HeldPreview {
    let path = dir.path().join(name);
    std::fs::write(&path, BYTES).unwrap();
    HeldPreview::new(File::open(&path).unwrap(), "pdf", BYTES.len() as u64)
}

/// The helper uses socket-pair EOF to detect closure of every copy of the stored
/// descriptor.
fn linked_held() -> (UnixStream, HeldPreview) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    ours.set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    let fd: OwnedFd = theirs.into();
    (ours, HeldPreview::new(File::from(fd), "pdf", 1))
}

/// A timeout or would-block result means a copy of the other socket end remains open.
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

fn bytes_of(preview: HeldPreview) -> Vec<u8> {
    let mut got = Vec::new();
    preview.into_reader().read_to_end(&mut got).unwrap();
    got
}

/// Reloads and PDF range requests require repeated redemption. Read both results to
/// completion: two successful lookups alone would miss readers sharing one file offset and
/// returning an empty second response.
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

/// After `PREVIEW_IDLE` without redemption, expire the capability even if the phone still
/// retains its URL.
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

/// Check successful redemption just before idle expiry, or a store expiring every token
/// immediately would pass the expiry test.
#[test]
fn a_token_inside_the_idle_window_is_still_good() {
    let dir = tempdir();
    let c = clock();
    let s = TokenStore::new(c.clone());
    s.put("t1", held(&dir, "a.pdf"));

    c.advance(PREVIEW_IDLE - Duration::from_secs(1));
    assert!(s.redeem("t1").is_some());
}

/// Successful redemption refreshes idle expiry to support PDF paging and returning from
/// phone lock. Expiry has no `preview_refused` frame to explain a failed reload. Redeem
/// beyond the original idle window so a missing refresh cannot pass.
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

/// The absolute lifetime must bound descriptor retention despite repeated redemption. A
/// client with the token can refresh idle expiry indefinitely, so idle expiry alone is
/// insufficient. An attacker without the random token cannot perform that refresh.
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

/// Expiry must close the stored file, or unused previews would retain descriptors until
/// daemon restart.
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

#[test]
fn a_second_mint_from_one_session_retires_the_first() {
    let dir = tempdir();
    let s = TokenStore::new(clock());
    s.put_for_session("dev1", "t1", held(&dir, "a.pdf"));
    s.put_for_session("dev1", "t2", held(&dir, "b.pdf"));

    assert!(s.redeem("t1").is_none(), "the retired token still redeems");
    assert!(s.redeem("t2").is_some());
}

/// Retirement must close the descriptor as well as remove the token entry, or every
/// replaced preview leaks an open file.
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

/// A new token retires only the same session’s previous token. One enrolled device must not
/// cancel another device’s preview.
#[test]
fn a_mint_from_one_session_leaves_another_sessions_token_alone() {
    let dir = tempdir();
    let s = TokenStore::new(clock());
    s.put_for_session("dev1", "t1", held(&dir, "a.pdf"));
    s.put_for_session("dev2", "t2", held(&dir, "b.pdf"));

    assert!(s.redeem("t1").is_some());
    assert!(s.redeem("t2").is_some());
}

/// Check an unminted token independently. Successful lookups of inserted tokens do not
/// exclude an implementation returning `Some` for arbitrary input.
#[test]
fn a_token_nobody_minted_redeems_nothing() {
    let s = TokenStore::new(clock());
    assert!(s.redeem("t1").is_none());
}

/// Tokens contain 32 random OS bytes and are transferred once. Keep the first preview on a
/// duplicate token, since replacing it would change the document served at an existing
/// phone URL.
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

/// Enforce the verified length in `into_reader`: a caller omitting a bound would otherwise
/// serve extra bytes without an error. The range-serving `into_reader_at` must clamp offset
/// and count, including overflowing values, independently of route arithmetic.
/// Use a file longer than its verified length to distinguish clamping from an
/// ordinary EOF short read, reproducing a resident appending after verification.
#[test]
fn an_offset_reader_stops_at_the_verified_length() {
    let dir = tempdir();
    let path = dir.path().join("growing.pdf");
    std::fs::write(&path, b"0123456789ABCDEF").unwrap();
    let short = || HeldPreview::new(File::open(&path).unwrap(), "pdf", 10);

    let mut got = Vec::new();
    short().into_reader_at(0, 10).read_to_end(&mut got).unwrap();
    assert_eq!(got, b"0123456789", "the whole verified length");

    got.clear();
    short().into_reader_at(4, 3).read_to_end(&mut got).unwrap();
    assert_eq!(got, b"456", "an interior window");

    got.clear();
    short()
        .into_reader_at(6, u64::MAX)
        .read_to_end(&mut got)
        .unwrap();
    assert_eq!(got, b"6789", "a count past the ceiling read past it");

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

    // The whole-file `into_reader` delegates to `into_reader_at` and must retain its bound.
    got.clear();
    short().into_reader().read_to_end(&mut got).unwrap();
    assert_eq!(got, b"0123456789");
}
