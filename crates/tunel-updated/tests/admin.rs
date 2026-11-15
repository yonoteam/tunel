//! Integration tests for `admin.sock` — `crates/tunel-updated/src/admin.rs`
//! — driven against a real `serve_admin` bound to a real Unix socket,
//! backed by a real `Store`. Each test's doc comment states the property it
//! holds and the mutation that would break it.

use proto::testing::WAIT;

use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;

use tunel_updated::admin::{self, AdminOutcome, AdminRequest};
use tunel_updated::store::Store;

async fn spawn_server(store: std::sync::Arc<Store>) -> std::path::PathBuf {
    spawn_server_with_gate(store, std::sync::Arc::new(std::sync::Mutex::new(()))).await
}

async fn spawn_server_with_gate(
    store: std::sync::Arc<Store>,
    gate: std::sync::Arc<std::sync::Mutex<()>>,
) -> std::path::PathBuf {
    let dir = tempfile::tempdir().unwrap();
    let path = Box::leak(Box::new(dir)).path().join("admin.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    // Bound before the server task runs, so a connect queues rather than
    // racing it.
    tokio::spawn(admin::serve_admin(store, listener, gate));
    path
}

/// Property: a connection that never sends a newline is refused promptly
/// (never left open indefinitely, and never allowed to grow this process's
/// memory without bound) — the fix for a measured real defect: before this
/// bound existed, one such connection took this daemon from 8.8 MB to
/// 10.4 GB RSS in six seconds, since `read_line` into a plain `String` has
/// no ceiling of its own.
///
/// Mutation (performed and reverted; see the task report): in
/// `admin::handle_connection`, replace `(&mut reader).take(MAX_REQUEST_BYTES
/// + 1)` with `&mut reader` (an unbounded read). Run: with the byte cap
/// gone, nothing makes `read_until` return until the whole-connection
/// deadline backstop (15s) eventually fires — this test's own `WAIT` bound
/// (deliberately tight: the byte cap alone should refuse the request near-
/// instantly, with no timeout involved) times out first, and the
/// `assert!(read.is_ok(), ..)` fails.
#[tokio::test]
async fn an_oversized_request_is_refused_promptly_not_read_without_bound() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let socket = spawn_server(store).await;

    let stream = UnixStream::connect(&socket).await.unwrap();
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    // Far more than MAX_REQUEST_BYTES (8 KiB), no newline anywhere in it.
    let junk = vec![b'a'; 200 * 1024];
    // Best-effort: the server may already have closed its read side by the
    // time this finishes writing, which is fine -- either outcome is
    // consistent with "refused promptly."
    let _ = write_half.write_all(&junk).await;

    // Deliberately tight: with the byte cap in place, `read_until` hits its
    // limit and returns immediately -- no timeout involved at all. Without
    // it (the mutation this test is built to catch), the only thing that
    // would ever produce a response is the much longer whole-connection
    // deadline backstop, which this bound is comfortably under.
    let mut line = String::new();
    let read = tokio::time::timeout(WAIT, reader.read_line(&mut line)).await;
    assert!(
        read.is_ok(),
        "the server must refuse an oversized request promptly (well under the connection          deadline backstop), not merely eventually"
    );

    // The server must still be usable afterward -- this connection being
    // refused must not have wedged the whole listener.
    let second = UnixStream::connect(&socket).await.unwrap();
    let (second_read, mut second_write) = second.into_split();
    let mut second_reader = BufReader::new(second_read);
    second_write
        .write_all(b"{\"verb\":\"list\"}\n")
        .await
        .unwrap();
    let mut second_line = String::new();
    tokio::time::timeout(WAIT, second_reader.read_line(&mut second_line))
        .await
        .expect("timed out")
        .expect("read failed");
    assert!(
        second_line.contains("\"ok\":true"),
        "the server must still be serving new connections: {second_line:?}"
    );
}

/// Property: a valid `List` request against a fresh, empty store succeeds
/// and reports an empty audit — a basic protocol sanity check the OOM fix
/// above needs a passing baseline for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_well_formed_list_request_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let socket = spawn_server(store).await;

    // `try_request` is blocking, synchronous code -- run on the blocking
    // pool, not directly inline, or a single-worker-thread runtime would
    // deadlock the client against the server it is also driving.
    let outcome =
        tokio::task::spawn_blocking(move || admin::try_request(&socket, &AdminRequest::List))
            .await
            .unwrap();
    match outcome {
        AdminOutcome::Response(resp) => {
            assert!(resp.ok, "expected ok=true: {resp:?}");
            let text = resp.text.unwrap_or_default();
            assert!(text.contains("pinned signers:"), "{text}");
        }
        other => panic!("expected a Response, got {other:?}"),
    }
}

/// Property: at least [`admin::serve_admin`]'s own concurrency cap worth of
/// simultaneous, well-behaved connections are served without any of them
/// being refused outright — the cap queues excess connections rather than
/// dropping them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_well_formed_requests_are_all_served() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let socket = spawn_server(store).await;

    // `try_request` is a genuinely blocking, synchronous call (`main.rs`'s
    // own `trust`/`list` subcommands run no async executor at all) -- run
    // each on the blocking pool, never directly inside an async task, or a
    // single-worker-thread runtime would deadlock against the server it is
    // also driving.
    let mut handles = Vec::new();
    for _ in 0..8 {
        let socket = socket.clone();
        handles.push(tokio::task::spawn_blocking(move || {
            admin::try_request(&socket, &AdminRequest::List)
        }));
    }
    for handle in handles {
        match handle.await.unwrap() {
            AdminOutcome::Response(resp) => assert!(resp.ok),
            other => panic!("expected a Response, got {other:?}"),
        }
    }
}

/// Property: a peer whose uid does not match what the caller expects is
/// refused, not silently trusted — the actual call site
/// (`try_request_with_expected_uid`), not merely the pure decision function
/// it delegates to. An earlier version had three good unit tests for
/// `check_peer_is_this_caller` (the pure decision) and none at all for the
/// place that actually calls it against a real connection — a mutation that
/// made the real call site ignore that decision's result entirely would
/// have left the whole suite green.
///
/// Mutation (performed and reverted; see the task report): in
/// `try_request_with_expected_uid`, change `if let Err(msg) =
/// check_peer_is_this_caller(..) { return ...; }` to `let _ =
/// check_peer_is_this_caller(..);` (compute the decision, discard it,
/// proceed regardless). Run: this test's deliberately wrong `expected_uid`
/// (this process's own uid plus one, which cannot match the real peer) no
/// longer produces a refusal — the `AdminOutcome::Response` arm panics
/// instead of the expected `ConnectedButFailed`.
#[tokio::test]
async fn try_request_refuses_a_peer_running_as_the_wrong_uid() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let socket = spawn_server(store).await;

    // A uid that cannot be the real peer's own (this test process's uid),
    // simulating what an attacker's spoofed listener would look like from
    // this client's perspective without needing real privilege separation.
    let wrong_uid = admin::current_uid().wrapping_add(1);

    let outcome = tokio::task::spawn_blocking(move || {
        admin::try_request_with_expected_uid(&socket, &AdminRequest::List, wrong_uid)
    })
    .await
    .unwrap();

    match outcome {
        AdminOutcome::ConnectedButFailed(msg) => {
            assert!(
                msg.contains("uid"),
                "expected a message naming the uid mismatch: {msg:?}"
            );
        }
        other => panic!("expected ConnectedButFailed for a mismatched peer uid, got {other:?}"),
    }
}

/// Property: `try_request` itself (not the `_with_expected_uid` variant) —
/// the function `main.rs` actually calls in production — succeeds against a
/// real, same-uid peer. Pins `try_request`'s own one-line delegation
/// (`try_request_with_expected_uid(admin_socket, req, current_uid())`), not
/// just the decision the sibling test above pins directly.
///
/// Mutation: change `try_request`'s delegation to pass a fixed `0` instead
/// of `current_uid()`. Run: in this (unprivileged) test environment, the
/// real peer's uid is never `0`, so this test's own connection — a
/// perfectly legitimate same-uid peer — is refused, and the
/// `AdminOutcome::Response` match arm no longer matches.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn try_request_accepts_a_peer_running_as_the_same_uid() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let socket = spawn_server(store).await;

    let outcome =
        tokio::task::spawn_blocking(move || admin::try_request(&socket, &AdminRequest::List))
            .await
            .unwrap();
    assert!(
        matches!(outcome, AdminOutcome::Response(ref r) if r.ok),
        "expected a successful Response, got {outcome:?}"
    );
}

/// Property: `untrust` over `admin.sock` removes a pinned key named by its
/// full fingerprint, and refuses a prefix of it without removing anything.
///
/// Mutation: make the `Untrust` arm of `admin::run_request` answer `ok`
/// without calling `untrust_signer`. Run: the key is still pinned and the
/// final assertion fails.
#[tokio::test]
async fn untrust_over_admin_sock_removes_only_a_fully_named_key() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let key = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
    let fingerprint = store
        .trust_candidate(&hex::encode(key.verifying_key().as_bytes()))
        .unwrap();
    store.promote_candidate(&fingerprint).unwrap();
    let socket = spawn_server(std::sync::Arc::clone(&store)).await;

    let ask = |fingerprint: String| {
        let socket = socket.clone();
        tokio::task::spawn_blocking(move || {
            admin::try_request(&socket, &AdminRequest::Untrust { fingerprint })
        })
    };
    match ask(fingerprint[..4].to_string()).await.unwrap() {
        AdminOutcome::Response(resp) => assert!(!resp.ok, "a prefix must be refused"),
        other => panic!("expected a Response, got {other:?}"),
    }
    assert_eq!(store.pinned_signers().len(), 1);
    match ask(fingerprint.clone()).await.unwrap() {
        AdminOutcome::Response(resp) => assert!(resp.ok, "{:?}", resp.error),
        other => panic!("expected a Response, got {other:?}"),
    }
    assert!(store.pinned_signers().is_empty());
}

/// Property: `untrust` removes the key under the cross-socket gate, so it
/// serialises with a root approval's transition (which re-checks the signer
/// under that gate) and with a deploy's verification. While something holds
/// the gate the key stays pinned and the request does not return; once the
/// gate is released the removal lands. The approval side, refused once the
/// key is gone, is `tests/root.rs`'s
/// `an_untrust_before_the_transition_refuses_the_approval`.
///
/// Mutation: in `admin::run_request`, remove the gate from the `Untrust`
/// arm. Run: the key is gone while the gate is still held and the first
/// assertion fails.
#[tokio::test(flavor = "multi_thread")]
async fn untrust_waits_for_the_cross_socket_gate() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let key = ed25519_dalek::SigningKey::from_bytes(&[11u8; 32]);
    let fingerprint = store
        .trust_candidate(&hex::encode(key.verifying_key().as_bytes()))
        .unwrap();
    store.promote_candidate(&fingerprint).unwrap();
    let gate = std::sync::Arc::new(std::sync::Mutex::new(()));
    let socket =
        spawn_server_with_gate(std::sync::Arc::clone(&store), std::sync::Arc::clone(&gate)).await;

    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder_gate = std::sync::Arc::clone(&gate);
    let holder = std::thread::spawn(move || {
        let _guard = holder_gate.lock().unwrap();
        held_tx.send(()).unwrap();
        let _ = release_rx.recv();
    });
    tokio::task::spawn_blocking(move || held_rx.recv().unwrap())
        .await
        .unwrap();

    let request = tokio::task::spawn_blocking(move || {
        admin::try_request(&socket, &AdminRequest::Untrust { fingerprint })
    });
    proto::testing::window_async(
        std::time::Duration::from_millis(300),
        "the untrust reaches the daemon and meets the held gate",
    )
    .await;
    assert_eq!(
        store.pinned_signers().len(),
        1,
        "the key must stay pinned while the gate is held"
    );
    assert!(
        !request.is_finished(),
        "untrust returned while the gate was held"
    );

    release_tx.send(()).unwrap();
    holder.join().unwrap();
    match request.await.unwrap() {
        AdminOutcome::Response(resp) => assert!(resp.ok, "{:?}", resp.error),
        other => panic!("expected a Response, got {other:?}"),
    }
    assert!(store.pinned_signers().is_empty());
}
