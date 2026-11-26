//! Integration tests for `admin.sock` (`crates/tunel-updated/src/admin.rs`)
//! against a real `serve_admin` bound to a Unix socket and backed by a real
//! `Store`. Each test's doc comment states the property it checks and the
//! mutation that makes it fail.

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
    // The listener is bound before the server task starts, so a connect
    // queues in the backlog instead of racing the bind.
    tokio::spawn(admin::serve_admin(store, listener, gate));
    path
}

/// Property: a connection that never sends a newline is refused promptly,
/// without the request buffer growing without bound. Before the byte cap
/// existed, one such connection was measured taking this daemon from 8.8 MB
/// to 10.4 GB RSS in six seconds, because `read_line` into a `String` has no
/// limit of its own.
///
/// Mutation (performed and reverted): in `admin::handle_connection`, replace
/// `(&mut reader).take(MAX_REQUEST_BYTES + 1)` with `&mut reader`. Run: without
/// the byte cap, only `CONNECTION_DEADLINE` (15 s) could make `read_until`
/// return. This test's `WAIT` bound timed out first, and
/// `assert!(read.is_ok(), ..)` failed.
#[tokio::test]
async fn an_oversized_request_is_refused_promptly_not_read_without_bound() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let socket = spawn_server(store).await;

    let stream = UnixStream::connect(&socket).await.unwrap();
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    // Far more than `MAX_REQUEST_BYTES` (8 KiB), with no newline.
    let junk = vec![b'a'; 200 * 1024];
    // The server may close its read side before the write finishes. Either
    // write result is consistent with a prompt refusal.
    let _ = write_half.write_all(&junk).await;

    // With the byte cap, `read_until` stops at the limit and the server
    // answers at once. Without it, only the connection deadline produces a
    // response, and that deadline is longer than this bound.
    let mut line = String::new();
    let read = tokio::time::timeout(WAIT, reader.read_line(&mut line)).await;
    assert!(
        read.is_ok(),
        "the server must refuse an oversized request promptly (well under the connection          deadline backstop), not merely eventually"
    );

    // Refusing one connection must leave the listener accepting new ones.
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

/// Property: a valid `List` request against an empty store succeeds. This is
/// the passing baseline for the oversized-request test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_well_formed_list_request_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let socket = spawn_server(store).await;

    // `try_request` blocks, so it runs on the blocking pool. Inline on a
    // single worker thread it would deadlock against the server task on the
    // same runtime.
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

/// Property: more simultaneous well-formed connections than
/// [`admin::serve_admin`]'s concurrency cap are all served. The cap queues the
/// excess connections instead of dropping them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_well_formed_requests_are_all_served() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let socket = spawn_server(store).await;

    // `try_request` blocks (the `trust` and `list` subcommands in `main.rs`
    // run no async executor), so each call runs on the blocking pool. Inside
    // an async task on a single worker thread it would deadlock against the
    // server task on the same runtime.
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

/// Property: `try_request_with_expected_uid` refuses a peer whose uid differs
/// from the expected one. This tests the call site against a real
/// connection. Unit tests of `check_peer_is_this_caller` alone stay green when
/// the call site discards that function's result.
///
/// Mutation (performed and reverted): in `try_request_with_expected_uid`,
/// change
/// `if let Err(msg) = check_peer_is_this_caller(..) { return ...; }` to
/// `let _ = check_peer_is_this_caller(..);`. Run: the deliberately wrong
/// `expected_uid` (this process's uid plus one) no longer produced a refusal.
/// The `AdminOutcome::Response` arm panicked instead of the expected
/// `ConnectedButFailed`.
#[tokio::test]
async fn try_request_refuses_a_peer_running_as_the_wrong_uid() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let socket = spawn_server(store).await;

    // The server runs as this process's uid, so expecting a different uid
    // reproduces, from the client's side, a listener run by another account,
    // without needing a second account.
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

/// Property: `try_request`, the function `main.rs` calls, succeeds against a
/// peer running as the same uid. This checks its delegation
/// `try_request_with_expected_uid(admin_socket, req, current_uid())`.
///
/// Mutation: change `try_request`'s delegation to pass a fixed `0` instead
/// of `current_uid()`. Run: in the unprivileged test environment, the real
/// peer's uid was not `0`, the same-uid connection was refused, and the
/// `AdminOutcome::Response` match arm no longer matched.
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
/// without calling `untrust_signer`. Run: the key was still pinned and the
/// final assertion failed.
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

/// Property: `untrust` removes the key while holding the cross-socket gate,
/// so it is serialised with a root approval's transition (which re-checks the
/// signer under that gate) and with a deploy's verification. While another
/// thread holds the gate, the key stays pinned and the request does not
/// return. After the gate is released, the key is removed. The approval side,
/// refused after the key is removed, is
/// `an_untrust_before_the_transition_refuses_the_approval` in `tests/root.rs`.
///
/// Mutation: in `admin::run_request`, remove the gate from the `Untrust`
/// arm. Run: the key was gone while the gate was still held and the first
/// assertion failed.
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
