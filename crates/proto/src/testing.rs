//! Waiting in tests: one deadline, and no duration at any call site.
//!
//! A test that waits states *what* it waits for and *how to detect it*, never
//! how long. A passing wait returns as soon as its probe returns a value, so
//! the deadline only sets how long a failure takes to report. The deadline is
//! one constant, so raising it is a reviewed change here rather than a larger
//! literal at a call site. An expired wait is a failure to diagnose, not a
//! reason to raise the limit.
//!
//! The probe returns `Ok(Some(value))` when ready and `Ok(None)` when not yet
//! ready. `Err` means waiting cannot help (an I/O error, a disconnected
//! channel, a poisoned lock, a subject process that exited), and the wait
//! fails at once. A probe holds no lock across the tick and returns an owned
//! value.

/// Shared derivation code for conformance vectors. Vector data stays in one
/// directory per generator, as `crates/proto/tests/vectors/README.md`
/// describes.
pub mod vectors;

use std::future::Future;
use std::time::{Duration, Instant};

/// How long any ordinary condition may take to become true. Passing waits
/// return in milliseconds; this only bounds how long a failure takes to say so.
pub const WAIT: Duration = Duration::from_secs(2);

/// The time a real binary or script may take to start under concurrent
/// tests. It bounds a process start, not a product timing. Used as
/// `wait_past(PROCESS_START, …)`.
pub const PROCESS_START: Duration = Duration::from_secs(10);

const TICK: Duration = Duration::from_millis(5);

/// Waits up to [`WAIT`] for `probe` to answer, panicking with what was awaited
/// and why it stopped.
#[track_caller]
pub fn wait<T>(what: &str, probe: impl FnMut() -> Result<Option<T>, String>) -> T {
    match try_wait(what, probe) {
        Ok(value) => value,
        Err(failure) => panic!("{failure}"),
    }
}

/// For a wait that legitimately outlasts [`WAIT`]: `constant` is the product
/// constant (or [`PROCESS_START`]) that makes the condition slow, and the
/// deadline is that plus `WAIT`. Never a literal.
#[track_caller]
pub fn wait_past<T>(
    constant: Duration,
    what: &str,
    probe: impl FnMut() -> Result<Option<T>, String>,
) -> T {
    match poll(constant + WAIT, what, probe) {
        Ok(value) => value,
        Err(failure) => panic!("{failure}"),
    }
}

/// [`wait`] returning the failure instead of panicking, for a caller that adds
/// its own context (the daemon's state, for example) before reporting it.
pub fn try_wait<T>(
    what: &str,
    probe: impl FnMut() -> Result<Option<T>, String>,
) -> Result<T, String> {
    poll(WAIT, what, probe)
}

/// [`wait_past`] returning the failure, for a caller that must clean up (kill
/// a child that would otherwise outlive the test) before reporting it.
pub fn try_wait_past<T>(
    constant: Duration,
    what: &str,
    probe: impl FnMut() -> Result<Option<T>, String>,
) -> Result<T, String> {
    poll(constant + WAIT, what, probe)
}

/// [`wait`] for a test whose subject runs on the same async runtime, where a
/// blocking sleep would stall the very thing being waited on.
pub async fn wait_async<T, F, Fut>(what: &str, mut probe: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Option<T>, String>>,
{
    let start = Instant::now();
    loop {
        match judge(what, start, WAIT, probe().await) {
            Some(answer) => return answer.unwrap_or_else(|failure| panic!("{failure}")),
            None => tokio::time::sleep(TICK).await,
        }
    }
}

/// The one sanctioned sleep in a test: a deliberate interval in which nothing
/// should happen. The `why` argument documents the interval for the reader.
/// Where the real claim is that the daemon is idle, assert that instead.
pub fn window(interval: Duration, why: &str) {
    let _ = why;
    std::thread::sleep(interval);
}

/// [`window`] on an async runtime.
pub async fn window_async(interval: Duration, why: &str) {
    let _ = why;
    tokio::time::sleep(interval).await;
}

/// A binary of this workspace, as built beside the running test:
/// `target/<profile>/<name>`. Found from the test executable's own path
/// (`target/<profile>/deps/<test>`), so it follows `CARGO_TARGET_DIR` and the
/// profile. `cargo nextest run --workspace`, which the gate runs, builds every
/// workspace binary. After a narrower build the binary may be missing, and
/// this panics with the command that builds it.
#[track_caller]
pub fn workspace_bin(name: &str) -> std::path::PathBuf {
    let exe = std::env::current_exe().expect("the test executable's path");
    let profile_dir = exe
        .parent()
        .and_then(|deps| deps.parent())
        .unwrap_or_else(|| panic!("{} is not under target/<profile>/deps", exe.display()));
    let bin = profile_dir.join(name);
    if !bin.is_file() {
        panic!(
            "{} does not exist; build it first: cargo build -p {name}",
            bin.display()
        );
    }
    bin
}

fn poll<T>(
    limit: Duration,
    what: &str,
    mut probe: impl FnMut() -> Result<Option<T>, String>,
) -> Result<T, String> {
    let start = Instant::now();
    loop {
        if let Some(answer) = judge(what, start, limit, probe()) {
            return answer;
        }
        std::thread::sleep(TICK);
    }
}

fn judge<T>(
    what: &str,
    start: Instant,
    limit: Duration,
    answer: Result<Option<T>, String>,
) -> Option<Result<T, String>> {
    let elapsed = start.elapsed();
    match answer {
        Ok(Some(value)) => Some(Ok(value)),
        Err(why) => Some(Err(format!(
            "gave up waiting for {what} after {elapsed:?}: {why}"
        ))),
        Ok(None) if elapsed >= limit => Some(Err(format!(
            "timed out waiting for {what}: still not true after {elapsed:?} (limit {limit:?})"
        ))),
        Ok(None) => None,
    }
}

/// A loopback TCP address that refuses every connection for as long as this
/// value lives.
///
/// Binding a listener, reading its port and dropping it frees the port, and
/// tests run in parallel: another test's fake server can bind the same
/// ephemeral port before the request goes out, so the "refused" address
/// answers. This holds the port instead. The socket is bound and never
/// listens, so the kernel keeps the port reserved (no other bind gets it) and
/// answers a connect with a reset. Keep the value alive until the request is
/// done.
pub struct RefusedAddr {
    addr: std::net::SocketAddr,
    /// Held only so the port stays reserved until the guard drops.
    _fd: std::os::fd::OwnedFd,
}

impl RefusedAddr {
    pub fn new() -> Self {
        use std::os::fd::FromRawFd;
        // SAFETY: plain socket/bind/getsockname calls on a descriptor this
        // function creates and immediately owns; the sockaddr buffers are
        // local and correctly sized.
        unsafe {
            let raw = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
            assert!(raw >= 0, "socket: {}", std::io::Error::last_os_error());
            let fd = std::os::fd::OwnedFd::from_raw_fd(raw);
            let mut sa: libc::sockaddr_in = std::mem::zeroed();
            sa.sin_family = libc::AF_INET as libc::sa_family_t;
            sa.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
            let len = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
            let rc = libc::bind(raw, &sa as *const _ as *const libc::sockaddr, len);
            assert!(rc == 0, "bind: {}", std::io::Error::last_os_error());
            let mut got: libc::sockaddr_in = std::mem::zeroed();
            let mut got_len = len;
            let rc =
                libc::getsockname(raw, &mut got as *mut _ as *mut libc::sockaddr, &mut got_len);
            assert!(rc == 0, "getsockname: {}", std::io::Error::last_os_error());
            let port = u16::from_be(got.sin_port);
            Self {
                addr: std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                _fd: fd,
            }
        }
    }

    pub fn addr(&self) -> std::net::SocketAddr {
        self.addr
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Default for RefusedAddr {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::process::{Command, Stdio};

    #[test]
    fn a_refused_address_refuses_and_cannot_be_bound_while_held() {
        let held = RefusedAddr::new();
        let err = std::net::TcpStream::connect(held.addr()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::ConnectionRefused);
        let err = std::net::TcpListener::bind(held.addr()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
    }

    #[test]
    fn a_workspace_binary_that_was_not_built_says_how_to_build_it() {
        let failure =
            std::panic::catch_unwind(|| workspace_bin("no-such-tunel-binary")).unwrap_err();
        let text = failure
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_default();
        assert!(
            text.contains("build it first: cargo build -p no-such-tunel-binary"),
            "{text}"
        );
    }

    #[test]
    fn returns_the_value_as_soon_as_the_probe_has_one() {
        let mut turns = 0;
        let start = Instant::now();
        let got = wait("the third turn", || {
            turns += 1;
            Ok((turns == 3).then_some(turns))
        });
        assert_eq!(got, 3);
        assert!(start.elapsed() < WAIT / 4, "took {:?}", start.elapsed());
    }

    #[test]
    fn an_error_from_the_probe_fails_at_once_and_says_why() {
        let start = Instant::now();
        let failure = try_wait::<()>("a socket", || Err("connection refused".into())).unwrap_err();
        assert!(start.elapsed() < WAIT / 4, "took {:?}", start.elapsed());
        assert!(failure.contains("a socket"), "{failure}");
        assert!(failure.contains("connection refused"), "{failure}");
    }

    #[test]
    fn a_subject_that_exits_mid_wait_fails_before_the_deadline_with_its_stderr() {
        let mut child = Command::new("sh")
            .args(["-c", "sleep 0.1; echo 'cannot bind' >&2; exit 3"])
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn sh");
        let start = Instant::now();
        let failure = try_wait::<()>("the daemon to listen", || match child.try_wait() {
            Ok(None) => Ok(None),
            Ok(Some(status)) => {
                let mut stderr = String::new();
                let _ = child.stderr.take().unwrap().read_to_string(&mut stderr);
                Err(format!("exited {status}: {}", stderr.trim()))
            }
            Err(e) => Err(e.to_string()),
        })
        .unwrap_err();
        assert!(start.elapsed() < WAIT / 2, "took {:?}", start.elapsed());
        assert!(failure.contains("the daemon to listen"), "{failure}");
        assert!(failure.contains("exit status: 3"), "{failure}");
        assert!(failure.contains("cannot bind"), "{failure}");
    }

    #[test]
    fn a_condition_that_never_holds_times_out_at_wait() {
        let start = Instant::now();
        let failure = try_wait::<()>("the impossible", || Ok(None)).unwrap_err();
        let elapsed = start.elapsed();
        assert!(elapsed >= WAIT && elapsed < WAIT * 2, "took {elapsed:?}");
        assert!(
            failure.contains("timed out waiting for the impossible"),
            "{failure}"
        );
    }

    #[test]
    fn wait_past_allows_the_named_constant_on_top_of_wait() {
        let constant = Duration::from_millis(300);
        let start = Instant::now();
        let failure = std::panic::catch_unwind(|| {
            wait_past::<()>(constant, "a slow expiry", || Ok(None));
        })
        .unwrap_err();
        let elapsed = start.elapsed();
        assert!(elapsed >= constant + WAIT, "took {elapsed:?}");
        let failure = failure.downcast_ref::<String>().expect("a message");
        assert!(failure.contains("a slow expiry"), "{failure}");
    }

    #[test]
    fn window_waits_the_whole_interval() {
        let start = Instant::now();
        window(Duration::from_millis(30), "nothing should arrive");
        assert!(start.elapsed() >= Duration::from_millis(30));
    }

    #[tokio::test]
    async fn wait_async_returns_when_ready_and_fails_at_once_on_an_error() {
        let mut turns = 0;
        assert_eq!(
            wait_async("the second turn", || {
                turns += 1;
                let ready = turns == 2;
                async move { Ok(ready.then_some("ready")) }
            })
            .await,
            "ready"
        );
        let start = Instant::now();
        let failed = tokio::spawn(async {
            wait_async::<(), _, _>("a channel", || async { Err("disconnected".to_string()) }).await
        })
        .await
        .unwrap_err();
        assert!(failed.is_panic());
        assert!(start.elapsed() < WAIT / 4, "took {:?}", start.elapsed());
    }
}
