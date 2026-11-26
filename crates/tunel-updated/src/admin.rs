//! Desk administration of a running daemon through root-owned `admin.sock`
//! (mode `0600`). Desk commands require root to reach the store directory.
//!
//! The daemon holds the store's whole-directory `flock` for its lifetime.
//! Opening another blocking store from a desk command would hang without
//! output. This was reproduced with both `trust` and `list`, which exited
//! only on an external timeout. Enrollment needs the daemon running to
//! receive `deploy_enroll` over `card.sock`, so stopping it is not a usable
//! prerequisite for the subsequent `trust` command.
//!
//! The server reuses the daemon's open [`Store`] without acquiring another
//! flock. Desk commands try [`try_request`] first and fall back to a
//! nonblocking store open only if the connection fails. A connected client
//! reports I/O, peer or parsing failures as [`AdminOutcome::ConnectedButFailed`]
//! and must not open the store directly. A daemon refusal is returned in
//! [`AdminOutcome::Response`], also without a fallback.
//! Callers must print a result or a refusal for both socket and direct-store
//! requests, including when the daemon is stopped or fails after connecting.
//!
//! Requests promote candidate keys, remove pinned keys, or list the audit
//! state. Both the server and the direct-store fallback use [`audit_text`]
//! so candidate filtering and displayed state stay consistent.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::ceremony;
use crate::store::Store;

/// Desk requests use newline-terminated JSON with one request and response
/// per connection.
/// Like `stage.sock`, desk administration has low traffic and needs no
/// persistent connection, unlike `card.sock`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum AdminRequest {
    /// Promote the stored candidate key with this fingerprint to a pinned
    /// signer through [`crate::ceremony::promote`].
    Trust { fingerprint: String },
    /// Remove the pinned key named by its full fingerprint through
    /// [`Store::untrust_signer`].
    /// Subsequent deploy and root approvals cannot use the removed key.
    Untrust { fingerprint: String },
    /// Return [`audit_text`], the same text the direct-store fallback prints.
    List,
}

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

/// The time limit bounds the server's response write and the synchronous
/// client's I/O.
/// Time limits cannot bound bytes received within them, so server request
/// reads also need [`MAX_REQUEST_BYTES`].
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// The deadline bounds the entire server request read so trickling bytes
/// cannot keep it open indefinitely. Per-read timeouts and byte caps alone
/// cannot do that.
const CONNECTION_DEADLINE: Duration = Duration::from_secs(15);

/// The cap leaves room for small JSON requests while bounding allocation before a
/// newline arrives. Without this cap, one newline-free request grew the
/// process from 8.8 MB to 10.4 GB RSS in six seconds: `read_line` has no byte
/// bound, and timeouts cannot bound allocation within their time window.
/// The socket is root-only, so this measurement concerns availability rather
/// than privilege escalation. The OOM killer can terminate unrelated processes.
const MAX_REQUEST_BYTES: u64 = 8 * 1024;

/// Queue excess connections in async tasks rather than assigning a
/// blocking-pool thread to each. Desk traffic needs little concurrency.
const MAX_CONCURRENT_CONNECTIONS: usize = 4;

/// The admin server reuses the daemon's open store to avoid contending for
/// its lifetime flock.
/// An accept failure stops the server.
///
/// Hold `cross_socket_gate` during key removal to serialize with deploy
/// verification and root approvals, which recheck the signer and mark the
/// command running under that gate. Once `untrust` returns, subsequent
/// approvals cannot use that key.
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
                Err(_) => return, // The server never explicitly closes this semaphore.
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
        Ok(Ok(0)) => return Ok(()),
        Ok(Ok(_)) if !line.ends_with(b"\n") => AdminResponse::err(format!(
            "request exceeded {MAX_REQUEST_BYTES} bytes without a newline"
        )),
        Ok(Ok(_)) => {
            line.pop();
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

/// Run in `spawn_blocking` because all request variants access store files.
fn run_request(store: &Store, gate: &std::sync::Mutex<()>, req: AdminRequest) -> AdminResponse {
    match req {
        AdminRequest::Trust { fingerprint } => match ceremony::promote(store, &fingerprint) {
            Ok(()) => AdminResponse::ok(),
            Err(err) => AdminResponse::err(err.to_string()),
        },
        AdminRequest::Untrust { fingerprint } => {
            // Desk commands can block until approvals finish the transition
            // from signature verification to execution under this gate.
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

/// Render signers, candidates, pending stage and install log for both socket
/// and direct-store callers. Filter candidates to `.pub`, matching
/// [`Store::pinned_signers`], so temporary `<fingerprint>.tmp<pid>` files
/// left by interrupted atomic writes are not shown as trustable candidates.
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
                    continue;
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
            // Report unreadability separately so an audit cannot report an
            // unreadable candidate directory as empty.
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

#[derive(Debug)]
pub enum AdminOutcome {
    /// Connection failed, as when the daemon is not running. Callers may try
    /// a nonblocking store open, which still refuses if another process
    /// holds the lock.
    NotRunning,
    Response(AdminResponse),
    /// Connection succeeded but peer verification, I/O or reply parsing
    /// failed. Report the message to the operator without opening the store
    /// directly: a connected socket is not evidence the store lock is free.
    /// The message is intended for direct display and includes the socket path
    /// on peer verification failures, plus error text for I/O or parsing failures.
    ConnectedButFailed(String),
}

/// Synchronous desk commands block on the socket without an async executor.
pub fn try_request(admin_socket: &Path, req: &AdminRequest) -> AdminOutcome {
    try_request_with_expected_uid(admin_socket, req, current_uid())
}

/// The client accepts an expected uid so `tests/admin.rs` can pass the caller
/// uid plus one against a real listener and verify this call site refuses a
/// mismatch.
/// Measured: replacing the real check with
/// `peer_uid(&stream).unwrap_or_else(current_uid)` compared the peer against
/// itself and left every test in this crate passing before `tests/admin.rs`
/// exercised this function with a wrong `expected_uid`. Unit tests of
/// [`check_peer_is_this_caller`] alone did not detect that call-site mutation.
/// Production uses [`try_request`], which always passes [`current_uid`].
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

    // Verify the peer before sending a request or trusting a reply. A live
    // measurement showed that a writable parent directory let an operator-uid
    // process replace `admin.sock` and forge signer lists and promotion replies.
    // The mode restriction in `main.rs::bind_narrowed` protects the directory,
    // and this check authenticates the listener even if its path was replaced.
    //
    // Compare with the caller's effective uid rather than a fixed 0. Desk
    // commands run as root via `prompt_pswd`, so production requires a root
    // peer and rejects an operator-uid replacement listener. An unprivileged
    // caller cannot connect to the real root-owned 0600 socket: it returns
    // `NotRunning`, then the CLI's nonblocking `Store::try_open` refuses.
    //
    // The server needs no corresponding peer check because socket permissions
    // already restrict clients to root. A mismatched listener is
    // `ConnectedButFailed`: do not open the store directly after connecting
    // to a replacement socket.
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

/// Test credential decisions with fabricated uids because the suite runs
/// without root or a second uid. A real connection with a mismatched expected
/// uid tests the call site, but does not reproduce a cross-uid socket forgery.
fn check_peer_is_this_caller(peer: Option<u32>, caller: u32) -> Result<(), String> {
    match peer {
        Some(uid) if uid == caller => Ok(()),
        Some(uid) => Err(format!(
            "the process is running as uid {uid}, not this caller's own uid {caller}"
        )),
        None => Err("could not read the peer credentials of whatever is listening".to_string()),
    }
}

/// Peer checks use the effective uid: root in production, and the test runner's
/// uid in unprivileged tests.
pub fn current_uid() -> u32 {
    // SAFETY: `geteuid()` takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

/// Unreadable credentials return `None`, which [`try_request`] refuses.
/// Use a local libc call, matching `stage.rs`'s `read_peer_identity`, to
/// avoid a dependency on `tunel-cp`.
fn peer_uid(stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    use std::os::unix::io::AsRawFd as _;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: The stream owns its descriptor and outlives this call. The
    // `cred` buffer is a `ucred`, and `len` specifies exactly its size.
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

    #[test]
    fn check_peer_is_this_caller_accepts_a_matching_uid() {
        assert!(check_peer_is_this_caller(Some(1000), 1000).is_ok());
    }

    /// A replacement socket runs as the operator uid, unlike the root daemon
    /// and desk client. Refuse that mismatch and identify both uids.
    ///
    /// Mutation: replace the `Some(uid) if uid == caller` arm with
    /// `Some(uid) => Ok(())`.
    /// Run: the test's `assert!(result.is_err())` failed because the mismatched
    /// peer was accepted.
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

    #[test]
    fn check_peer_is_this_caller_refuses_an_unreadable_peer() {
        assert!(check_peer_is_this_caller(None, 0).is_err());
    }

    /// Check the kernel credentials used by `tests/admin.rs` and
    /// `tests/main_cli.rs` against the effective uid, without a forged peer.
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
