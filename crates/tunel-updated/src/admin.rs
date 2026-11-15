//! `admin.sock` — the desk's own channel into a *running* daemon.
//!
//! ## The bug this module exists to fix
//!
//! `Store::open` takes a blocking, whole-directory `flock` for as long as
//! the `Store` value lives (`store.rs`'s own module doc). `main.rs`'s `run`
//! subcommand holds one open for the daemon's entire lifetime. Before this
//! module existed, `trust`/`list` each called `Store::open` directly — so
//! either command, run while the daemon was up, blocked on that `flock`
//! forever, printing nothing at all — reproduced against the built binary:
//! both commands exited only on an external timeout, having produced no
//! output whatsoever.
//!
//! This is fatal to the desk ceremony specifically: a `deploy_enroll`
//! frame can only reach the daemon over a live `card.sock` connection —
//! meaning the daemon has to be running for a candidate to exist at all —
//! and `trust <fingerprint>` is the very next step. The ceremony's own
//! sequence made its own third step impossible.
//!
//! ## The fix
//!
//! `admin.sock` is a third socket, root-owned (`0600`, no group — every
//! caller of `trust`/`list` already has to be root, via `prompt_pswd`, to
//! reach the store's directory at all), served by [`serve_admin`] from
//! *the daemon's own already-open `Store`* — no new `flock` acquisition, so
//! no new contention. `main.rs`'s `trust`/`list` subcommands try this
//! socket first ([`try_request`]); only when connecting to it fails
//! outright (the ordinary daemon-not-running case) do they fall back to
//! opening the store directly, which is safe in that case because nothing
//! else holds the lock.
//!
//! **`try_request` distinguishes "not running" from "running but broken"
//! deliberately**, returning [`AdminOutcome::NotRunning`] only when the
//! connection itself could not be established. Any failure *after* that —
//! a malformed reply, a request the daemon refused, a mid-conversation I/O
//! error — is reported as [`AdminOutcome::ConnectedButFailed`] and must
//! **not** fall back to a direct `Store::open`: the daemon evidently is
//! running (we just spoke to it), so a direct open would reintroduce the
//! very hang this module exists to close. Never silence, in either
//! direction — a legible refusal instead.
//!
//! Two requests only: [`AdminRequest::Trust`] (delegates to
//! [`crate::ceremony::promote`]) and [`AdminRequest::List`] (returns
//! [`audit_text`]'s output). [`audit_text`] is the single source both the
//! admin server and `main.rs`'s own direct-`Store` fallback path use to
//! render `list`'s output, so the two can never drift into showing the
//! desk two different accounts of the same store — an earlier version had
//! exactly that drift, where the two paths filtered `candidates/` by
//! different rules (see [`audit_text`]'s own doc comment).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::ceremony;
use crate::store::Store;

/// One request `admin.sock` accepts. Newline-terminated JSON, one per
/// connection — the same "one request, one response, then close" shape
/// `stage.sock` uses, chosen for the same reason: this channel is
/// desk-only, low-traffic, and does not need a persistent connection the
/// way `card.sock` does.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum AdminRequest {
    /// Promote a candidate deploy-signing key already filed under
    /// `fingerprint` — see [`crate::ceremony::promote`].
    Trust { fingerprint: String },
    /// Remove a pinned deploy-signing key, named by its full fingerprint —
    /// see [`crate::store::Store::untrust_signer`]. Nothing it signs (a
    /// deploy or a root command) is trusted afterwards.
    Untrust { fingerprint: String },
    /// The audit dump [`audit_text`] produces.
    List,
}

/// `admin.sock`'s single response shape, for either request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl AdminResponse {
    fn ok() -> Self {
        Self {
            ok: true,
            error: None,
            text: None,
        }
    }
    fn ok_text(text: String) -> Self {
        Self {
            ok: true,
            error: None,
            text: Some(text),
        }
    }
    fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(message.into()),
            text: None,
        }
    }
}

/// A read/write timeout applied to a single I/O call on `admin.sock` — this
/// socket is root-only and low-traffic, but nothing in this crate leaves a
/// connection unbounded on principle (`stage.rs`'s and `card.rs`'s own
/// module docs both name the same reasoning). **Bounds time, not bytes** —
/// see [`MAX_REQUEST_BYTES`] for the bound that actually matters here.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// The whole-connection deadline: bounds a caller that trickles bytes just
/// under a single read's own progress requirement, which neither
/// [`IO_TIMEOUT`] alone nor [`MAX_REQUEST_BYTES`] alone catches — the same
/// two-deadline shape `stage.rs`'s own module doc explains for the same
/// reason.
const CONNECTION_DEADLINE: Duration = Duration::from_secs(15);

/// The request line's own cap. Every real request this protocol ever sends
/// is a few dozen bytes (`{"verb":"list"}`, or `{"verb":"trust",
/// "fingerprint":"<8 hex chars>"}`); this is generous headroom, not a tight
/// fit, and it is the bound that actually matters: a connection sending no
/// newline was measured driving this process from 8.8 MB to 10.4 GB RSS in
/// six seconds before this cap existed, because `read_line` into a plain
/// `String` has no ceiling of its own and [`IO_TIMEOUT`]/
/// [`CONNECTION_DEADLINE`] bound wall-clock time, not how many bytes arrive
/// within it. Root-only reachable, so this was availability, not
/// escalation — but the OOM killer does not confine its choice of victim to
/// whatever connected to this socket.
const MAX_REQUEST_BYTES: u64 = 8 * 1024;

/// How many `admin.sock` connections this server will service at once — the
/// same `stage.sock`-style defense against a caller opening far more
/// connections than the cap, queuing them cheaply at the async accept loop
/// instead of one blocking-pool thread each. This socket is desk-only and
/// low-traffic; a small cap costs an honest caller nothing.
const MAX_CONCURRENT_CONNECTIONS: usize = 4;

/// Serves `admin.sock` until the listener errs out (daemon shutdown). Reuses
/// the daemon's own already-open `store` — this is the entire point: no new
/// `flock` acquisition, so a `trust`/`list` routed here can never contend
/// with the daemon for the lock that used to hang them.
///
/// `cross_socket_gate` is the daemon's one gate. `untrust` holds it around
/// the key's removal, so it serialises with a root approval's transition
/// (which re-checks the signer and marks the command running under that
/// gate) and with a deploy's verification: an untrust that returns has
/// taken effect for every approval that runs after it.
pub async fn serve_admin(
    store: Arc<Store>,
    listener: UnixListener,
    cross_socket_gate: Arc<std::sync::Mutex<()>>,
) {
    let permits = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_CONNECTIONS));
    loop {
        let (stream, _addr) = match listener.accept().await {
            Ok(pair) => pair,
            Err(err) => {
                tracing::warn!(error = %err, "admin.sock: accept failed; stopping");
                return;
            }
        };
        let store = Arc::clone(&store);
        let permits = Arc::clone(&permits);
        let gate = Arc::clone(&cross_socket_gate);
        tokio::spawn(async move {
            let _permit = match permits.acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => return, // the semaphore is never explicitly closed
            };
            if let Err(err) = handle_connection(store, gate, stream).await {
                tracing::warn!(error = %err, "admin.sock: a connection ended with an error");
            }
        });
    }
}

async fn handle_connection(
    store: Arc<Store>,
    gate: Arc<std::sync::Mutex<()>>,
    stream: UnixStream,
) -> anyhow::Result<()> {
    use tokio::io::AsyncReadExt as _;

    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = Vec::new();
    let read = tokio::time::timeout(CONNECTION_DEADLINE, async {
        let mut limited = (&mut reader).take(MAX_REQUEST_BYTES + 1);
        limited.read_until(b'\n', &mut line).await
    })
    .await;

    let response = match read {
        Ok(Ok(0)) => return Ok(()), // clean EOF before a request arrived
        Ok(Ok(_)) if !line.ends_with(b"\n") => AdminResponse::err(format!(
            "request exceeded {MAX_REQUEST_BYTES} bytes without a newline"
        )),
        Ok(Ok(_)) => {
            line.pop(); // trailing '\n'
            match std::str::from_utf8(&line) {
                Ok(text) => match serde_json::from_str::<AdminRequest>(text.trim()) {
                    Ok(req) => {
                        let store = Arc::clone(&store);
                        tokio::task::spawn_blocking(move || run_request(&store, &gate, req))
                            .await
                            .unwrap_or_else(|join_err| {
                                AdminResponse::err(format!("internal error: {join_err}"))
                            })
                    }
                    Err(err) => AdminResponse::err(format!("malformed request: {err}")),
                },
                Err(err) => AdminResponse::err(format!("request was not valid UTF-8: {err}")),
            }
        }
        Ok(Err(err)) => AdminResponse::err(format!("read failed: {err}")),
        Err(_) => AdminResponse::err("timed out waiting for a request"),
    };
    let mut out = serde_json::to_string(&response).unwrap_or_else(|_| {
        "{\"ok\":false,\"error\":\"could not serialize the response\"}".to_string()
    });
    out.push('\n');
    let _ = tokio::time::timeout(IO_TIMEOUT, write_half.write_all(out.as_bytes())).await;
    Ok(())
}

/// The synchronous body of one request, run inside `spawn_blocking` since
/// both branches touch the filesystem through `store`.
fn run_request(store: &Store, gate: &std::sync::Mutex<()>, req: AdminRequest) -> AdminResponse {
    match req {
        AdminRequest::Trust { fingerprint } => match ceremony::promote(store, &fingerprint) {
            Ok(()) => AdminResponse::ok(),
            Err(err) => AdminResponse::err(err.to_string()),
        },
        AdminRequest::Untrust { fingerprint } => {
            // A desk command may wait: it blocks until no approval is
            // between its signature check and its run.
            let gate = gate.lock().unwrap_or_else(|e| e.into_inner());
            let removed = store.untrust_signer(&fingerprint);
            drop(gate);
            match removed {
                Ok(()) => AdminResponse::ok(),
                Err(err) => AdminResponse::err(err.to_string()),
            }
        }
        AdminRequest::List => AdminResponse::ok_text(audit_text(store)),
    }
}

/// What `list` prints — the pinned signers, any candidates awaiting
/// `trust`, the pending stage (if any), and the install log. Used both by
/// [`run_request`]'s `List` branch (when routed through the running daemon)
/// and directly by `main.rs`'s fallback path (when it is not) — **the same
/// function, not two independently written renderers**: an earlier version
/// had `main.rs` list candidate fingerprints with a bare `read_dir` +
/// `file_stem()`, no extension filter,
/// while `Store::pinned_signers` (reused for the signers half) filters
/// `signers/` to `.pub` files only — so a crashed `write_atomic` leaving a
/// `<fingerprint>.tmp<pid>` behind in `candidates/` would have been listed
/// as a real candidate, one `trust <fingerprint>` would then refuse. This
/// function filters `candidates/` to `.pub` the same way, for the same
/// reason.
pub fn audit_text(store: &Store) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();

    let _ = writeln!(out, "pinned signers:");
    let signers = store.pinned_signers();
    if signers.is_empty() {
        let _ = writeln!(out, "  none");
    }
    for signer in &signers {
        let _ = writeln!(out, "  {}", signer.fingerprint);
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "candidates awaiting `trust`:");
    match std::fs::read_dir(store.root().join(crate::store::CANDIDATES_DIR)) {
        Ok(entries) => {
            let mut any_candidate = false;
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("pub") {
                    continue; // matches `Store::pinned_signers`' own filter — see this fn's doc
                }
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    let _ = writeln!(out, "  {stem}");
                    any_candidate = true;
                }
            }
            if !any_candidate {
                let _ = writeln!(out, "  none");
            }
        }
        Err(err) => {
            // Distinct from "none": an unreadable directory is not the same
            // fact as a genuinely empty one, and rendering them identically
            // would show a desk audit "none" when the true answer is "could
            // not tell."
            let _ = writeln!(out, "  (could not list candidates/: {err})");
        }
    }

    let _ = writeln!(out);
    match store.pending() {
        Some(meta) => {
            let _ = writeln!(out, "pending stage:");
            let _ = writeln!(out, "  request_id      {}", meta.request_id);
            let _ = writeln!(out, "  sha256          {}", meta.sha256);
            let _ = writeln!(out, "  staged_at (ms)  {}", meta.staged_at);
            let _ = writeln!(out, "  expires_at (ms) {}", meta.expires_at);
            let _ = writeln!(out, "  provenance      {}", meta.provenance);
            if let Some(commit) = &meta.claimed_commit {
                let _ = writeln!(out, "  claimed commit  {commit}");
            }
            if let Some(summary) = &meta.claimed_summary {
                let _ = writeln!(out, "  claimed summary {summary}");
            }
        }
        None => {
            let _ = writeln!(out, "pending stage: none");
        }
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "log:");
    match store.log_entries() {
        Ok(entries) => {
            if entries.is_empty() {
                let _ = writeln!(out, "  (empty)");
            }
            for entry in entries {
                let detail = entry
                    .detail
                    .map(|d| format!(" detail={d}"))
                    .unwrap_or_default();
                let serial = entry
                    .serial
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "-".to_string());
                let _ = writeln!(
                    out,
                    "  {ts} {event:?} request_id={request_id} sha256={sha256} serial={serial}{detail}",
                    ts = entry.ts,
                    event = entry.event,
                    request_id = entry.request_id,
                    sha256 = entry.sha256,
                );
            }
        }
        Err(err) => {
            let _ = writeln!(out, "  (could not read log.jsonl: {err})");
        }
    }

    out
}

// -------------------------------------------------------------- client side

/// What [`try_request`] found.
#[derive(Debug)]
pub enum AdminOutcome {
    /// The connection itself could not be established — the ordinary
    /// "daemon is not running" case. Safe to fall back to a direct
    /// `Store::open`: if nothing answered on this socket, nothing else
    /// should be holding the store's lock either.
    NotRunning,
    /// The daemon answered.
    Response(AdminResponse),
    /// The connection was established but something afterward failed (a
    /// write, a read, a malformed reply). **Must not** be treated as
    /// "not running" — the daemon evidently is, so falling back to a direct
    /// `Store::open` here would reintroduce the hang this module exists to
    /// close. Carries a message safe to show the operator directly (never a
    /// path or other internal detail beyond what the underlying I/O error
    /// itself already states).
    ConnectedButFailed(String),
}

/// Tries `admin_socket` for `req`, blocking (this is called from `main.rs`'s
/// synchronous `trust`/`list` subcommands, which run no async executor at
/// all — see that module's own doc comment for why only `run` pays for
/// one).
pub fn try_request(admin_socket: &Path, req: &AdminRequest) -> AdminOutcome {
    try_request_with_expected_uid(admin_socket, req, current_uid())
}

/// [`try_request`] with the uid it requires the peer to match exposed as a
/// parameter, rather than always this process's own — **not** how
/// production ever calls this (`try_request` always passes
/// [`current_uid`]); this exists so the security-relevant call site itself
/// has a direct test, not only the pure decision function
/// ([`check_peer_is_this_caller`]) it calls. An earlier version pinned only
/// that decision function with unit tests and left this call site
/// completely untested — a mutation replacing the real check with
/// `peer_uid(&stream).unwrap_or_else(current_uid)` (comparing the peer
/// against itself, so any peer at all is accepted) left every test in this
/// crate green. `tests/admin.rs` now binds a real listener and calls this
/// function with a deliberately wrong `expected_uid` (this process's own
/// uid plus one), which cannot happen by accident in production but proves
/// the wiring — not just the decision — actually refuses a mismatch.
pub fn try_request_with_expected_uid(
    admin_socket: &Path,
    req: &AdminRequest,
    expected_uid: u32,
) -> AdminOutcome {
    use std::io::{BufRead as _, Write as _};

    let mut stream = match std::os::unix::net::UnixStream::connect(admin_socket) {
        Ok(s) => s,
        Err(_) => return AdminOutcome::NotRunning,
    };

    // Verify the peer is running as the expected uid **before** sending or
    // trusting anything it says. A live measurement found this was the
    // missing half of the desk-ceremony forgery a permissive parent
    // directory allowed (see `main.rs::bind_narrowed`'s own doc comment):
    // an unprivileged caller who unlinks the real `admin.sock` and binds
    // their own listener in its place is happy to answer with a fabricated
    // `pinned signers` list and a fake `promoted candidate ... to a pinned
    // signer` — this client would otherwise have no way to tell that reply
    // apart from the real daemon's.
    //
    // `try_request` always passes **this process's own effective uid**, not
    // a hardcoded `0`: in production `trust`/`list` are always run as root
    // (`prompt_pswd`), so that is exactly "peer is root" there — the
    // property that actually matters, since the real daemon is root and an
    // attacker able to unlink the socket is (a resident is not sandboxed
    // from the operator) running as the *operator*, never
    // as root. It is also what keeps an unprivileged `trust`/`list`
    // invocation safe on its own: such a caller cannot reach a `0600`
    // root-owned `admin.sock` at all, so it falls through to `NotRunning`
    // and `main.rs`'s own `Store::try_open` fallback, which refuses
    // legibly rather than blocking — this function's own check is never
    // reached in that case.
    //
    // Checked here, not by the server: `admin.sock` is already `0600`
    // root-only, so nothing not already running as root can reach the
    // *server* side at all — the server has no analogous check to add. A
    // mismatched peer is reported as `ConnectedButFailed`, not
    // `NotRunning`: something did answer, and falling back to a direct
    // `Store::open` here would still be the wrong response to a spoofed
    // socket sitting in the real one's place.
    if let Err(msg) = check_peer_is_this_caller(peer_uid(&stream), expected_uid) {
        return AdminOutcome::ConnectedButFailed(format!(
            "{msg} at {}; refusing to trust its reply",
            admin_socket.display()
        ));
    }

    if let Err(err) = stream.set_read_timeout(Some(IO_TIMEOUT)) {
        return AdminOutcome::ConnectedButFailed(format!("could not set a read timeout: {err}"));
    }
    if let Err(err) = stream.set_write_timeout(Some(IO_TIMEOUT)) {
        return AdminOutcome::ConnectedButFailed(format!("could not set a write timeout: {err}"));
    }

    let mut line = match serde_json::to_string(req) {
        Ok(s) => s,
        Err(err) => {
            return AdminOutcome::ConnectedButFailed(format!(
                "could not serialize the request: {err}"
            ))
        }
    };
    line.push('\n');
    if let Err(err) = stream.write_all(line.as_bytes()) {
        return AdminOutcome::ConnectedButFailed(format!("write failed: {err}"));
    }

    let mut reader = std::io::BufReader::new(stream);
    let mut resp_line = String::new();
    if let Err(err) = reader.read_line(&mut resp_line) {
        return AdminOutcome::ConnectedButFailed(format!("read failed: {err}"));
    }
    if resp_line.trim().is_empty() {
        return AdminOutcome::ConnectedButFailed(
            "the daemon closed the connection without answering".to_string(),
        );
    }
    match serde_json::from_str::<AdminResponse>(resp_line.trim()) {
        Ok(resp) => AdminOutcome::Response(resp),
        Err(err) => AdminOutcome::ConnectedButFailed(format!("malformed reply: {err}")),
    }
}

/// The decision [`try_request`] makes from a peer's `SO_PEERCRED` uid,
/// factored out as a pure function so it can be tested with fabricated
/// inputs — this crate's own test suite runs as neither root nor two
/// distinct uids, so the actual cross-process spoof this guards against
/// cannot be reproduced end to end here; what can be, and is, tested
/// deterministically is that this decision itself is correct for every
/// combination of peer/caller uid.
fn check_peer_is_this_caller(peer: Option<u32>, caller: u32) -> Result<(), String> {
    match peer {
        Some(uid) if uid == caller => Ok(()),
        Some(uid) => Err(format!(
            "the process is running as uid {uid}, not this caller's own uid {caller}"
        )),
        None => Err("could not read the peer credentials of whatever is listening".to_string()),
    }
}

/// This process's own effective uid — what [`try_request`] compares a
/// peer's `SO_PEERCRED` uid against. See that function's own comment for
/// why comparing against this rather than a hardcoded `0` is both correct
/// in production (where the caller is always root) and testable outside it.
pub fn current_uid() -> u32 {
    // SAFETY: `geteuid()` takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

/// The peer uid of `stream`'s far end, via `SO_PEERCRED` — `None` if it
/// could not be read at all, which [`try_request`] treats as a refusal, not
/// as "assume the best." Reimplemented locally with a raw `libc` call
/// (matching `stage.rs`'s own `read_peer_identity`) rather than shared, per
/// this crate's own no-dependency-on-tunel-cp rule.
fn peer_uid(stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    use std::os::unix::io::AsRawFd as _;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `stream`'s descriptor is owned by `stream` and outlives this
    // call; `cred` is a `ucred` and `len` names exactly its size.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::addr_of_mut!(cred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 {
        return None;
    }
    Some(cred.uid)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Property: a peer whose uid matches the caller's own is accepted.
    #[test]
    fn check_peer_is_this_caller_accepts_a_matching_uid() {
        assert!(check_peer_is_this_caller(Some(1000), 1000).is_ok());
    }

    /// Property: a peer running as a *different* uid than the caller is
    /// refused, naming both uids — this is the exact decision that closes
    /// the desk-ceremony forgery: an attacker's spoofed `admin.sock` runs
    /// as the operator's own uid, never as the root the real daemon and the
    /// real `trust`/`list` caller both run as.
    ///
    /// Mutation: change the `Some(uid) if uid == caller` guard to always
    /// match (`Some(uid) => Ok(())`). Run: this test's `assert!(result.
    /// is_err())` fails, since a mismatched peer would now be accepted.
    #[test]
    fn check_peer_is_this_caller_refuses_a_mismatched_uid() {
        let result = check_peer_is_this_caller(Some(1000), 0);
        assert!(result.is_err());
        let msg = result.unwrap_err();
        assert!(
            msg.contains('0'),
            "expected the caller's own uid in the message: {msg:?}"
        );
        assert!(
            msg.contains("1000"),
            "expected the peer's uid in the message: {msg:?}"
        );
    }

    /// Property: a peer whose credentials could not be read at all is
    /// refused, not treated as "assume the best."
    #[test]
    fn check_peer_is_this_caller_refuses_an_unreadable_peer() {
        assert!(check_peer_is_this_caller(None, 0).is_err());
    }

    /// Sanity check that `current_uid` and the real kernel's own
    /// `SO_PEERCRED` agree with each other for a real, local connection —
    /// i.e. that a process connecting to its own freshly bound listener
    /// sees its own uid reported back, the ordinary (non-spoofed) case
    /// every other test in `tests/admin.rs` and `tests/main_cli.rs`
    /// exercises.
    #[test]
    fn peer_uid_of_a_real_local_connection_matches_current_uid() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("peercred-test.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        let (server_side, _addr) = listener.accept().unwrap();

        assert_eq!(peer_uid(&client), Some(current_uid()));
        assert_eq!(peer_uid(&server_side), Some(current_uid()));
    }
}
