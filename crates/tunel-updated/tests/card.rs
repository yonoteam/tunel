//! Integration tests for `card.sock` — `crates/tunel-updated/src/card.rs` —
//! driven against a real `serve_card_with_config_and_gate` bound to a real Unix
//! socket, backed by a real [`Store`] on a real temp directory. Each test's
//! doc comment states the property it holds and the mutation that would
//! break it, per this round's standing testing requirement.

use proto::testing::{wait, window_async, WAIT};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;

use proto::update::{deploy_inner_string, DeployOutcome, TunToUpdater, UpdaterToTun};
use tunel_updated::card::CardConfig;
use tunel_updated::store::{
    LogEvent, RollbackFailedFlag, StagedMeta, Store, WatchdogPhase, WatchdogState,
};
use tunel_updated::watchdog::{Restarter, SystemClock, INSTALL_FAILED};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

// -------------------------------------------------------------- fixtures

fn card_scratch_in(parent: impl AsRef<Path>) -> tempfile::TempDir {
    let parent = parent.as_ref();
    std::fs::create_dir_all(parent).expect("create card fixture scratch parent");
    tempfile::tempdir_in(parent).expect("create card fixture scratch directory")
}

#[test]
fn card_fixture_creates_its_missing_scratch_parent() {
    let outer = card_scratch_in("../../tmp");
    let parent = outer.path().join("missing/scratch");
    assert!(
        !parent.exists(),
        "the isolated scratch parent starts absent"
    );
    let scratch = card_scratch_in(&parent);
    assert!(scratch.path().is_dir());
    assert_eq!(scratch.path().parent(), Some(parent.as_path()));
    eprintln!("created card fixture scratch under initially absent {parent:?}");
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn far_future() -> u64 {
    now_ms() + 15 * 60 * 1000
}

fn fresh_id() -> String {
    let mut raw = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
    hex::encode(raw)
}

fn pin_signer(store: &Store, verifying_key_hex: &str) {
    let fingerprint = store.trust_candidate(verifying_key_hex).unwrap();
    store.promote_candidate(&fingerprint).unwrap();
}

/// Stages a plain, hand-built (non-tar-validated) bundle directly through
/// `Store::record_stage` — sufficient for every test here that only needs a
/// pending stage to exist and does not exercise the real install path (that
/// path's own tests use [`stage_real_bundle`] instead, below).
fn stage_meta(store: &Store, request_id: &str, sha256: &str, expires_at: u64) -> StagedMeta {
    let scratch = tempfile::tempdir().unwrap();
    let bundle_path = scratch.path().join("incoming.bundle");
    std::fs::write(&bundle_path, b"pretend-bundle-bytes").unwrap();
    let meta = StagedMeta {
        request_id: request_id.to_string(),
        sha256: sha256.to_string(),
        targets: vec![],
        staged_at: now_ms(),
        expires_at,
        provenance: "test harness".to_string(),
        claimed_commit: None,
        claimed_summary: None,
    };
    store.record_stage(meta.clone(), &bundle_path).unwrap();
    meta
}

/// A real, tar-valid bundle — three binaries plus one pwa asset — staged for
/// real through `Store::record_stage`, for the tests that exercise the whole
/// verify -> mint -> consume -> install sequence [`crate::card::run_response`]
/// actually runs.
fn stage_real_bundle(store: &Store, seed: &str) -> StagedMeta {
    let mut builder = tar::Builder::new(Vec::new());
    let mut add = |path: &str, content: &[u8]| {
        let mut header = tar::Header::new_ustar();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, path, content).unwrap();
    };
    add("bin/tunneld", format!("tunneld-{seed}").as_bytes());
    add("bin/tunel-cp", format!("tunel-cp-{seed}").as_bytes());
    add(
        "bin/tunel-resident",
        format!("tunel-resident-{seed}").as_bytes(),
    );
    add("pwa/app.js", b"console.log(1);");
    add("pwa/sw.js", b"const CACHE = 'tunel-shell-0123456789ab';");
    let bytes = builder.into_inner().unwrap();
    let sha256 = hex::encode(Sha256::digest(&bytes));

    let scratch = tempfile::tempdir().unwrap();
    let bundle_path = scratch.path().join("incoming.bundle");
    std::fs::write(&bundle_path, &bytes).unwrap();
    let meta = StagedMeta {
        request_id: fresh_id(),
        sha256,
        targets: vec![
            proto::update::DeployTarget {
                name: "bin/tunneld".to_string(),
                bytes: format!("tunneld-{seed}").len() as u64,
            },
            proto::update::DeployTarget {
                name: "bin/tunel-cp".to_string(),
                bytes: format!("tunel-cp-{seed}").len() as u64,
            },
            proto::update::DeployTarget {
                name: "bin/tunel-resident".to_string(),
                bytes: format!("tunel-resident-{seed}").len() as u64,
            },
            proto::update::DeployTarget {
                name: "pwa/".to_string(),
                bytes: 16,
            },
        ],
        staged_at: now_ms(),
        expires_at: far_future(),
        provenance: "test harness".to_string(),
        claimed_commit: None,
        claimed_summary: None,
    };
    store.record_stage(meta.clone(), &bundle_path).unwrap();
    meta
}

fn signed_payload(meta: &StagedMeta, serial: u64, signing_key: &SigningKey) -> serde_json::Value {
    let message = deploy_inner_string(&meta.request_id, &meta.sha256, serial);
    let sig = signing_key.sign(message.as_bytes());
    json!({
        "action": "deploy",
        "request_id": meta.request_id,
        "bundle_sha256": meta.sha256,
        "serial": serial,
        "deploy_sig": B64.encode(sig.to_bytes()),
    })
}

// ------------------------------------------------------------------- wire IO

struct Client {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

#[derive(Debug)]
enum ReceiveOutcome {
    Frame(UpdaterToTun),
    TimedOut,
    Closed,
}

impl Client {
    async fn connect(path: &Path) -> Self {
        let stream = UnixStream::connect(path)
            .await
            .expect("connect to card.sock");
        Self::from_stream(stream)
    }

    fn from_stream(stream: UnixStream) -> Self {
        let (read_half, write_half) = stream.into_split();
        Self {
            reader: BufReader::new(read_half),
            writer: write_half,
        }
    }

    async fn send(&mut self, frame: &TunToUpdater) {
        let mut line = serde_json::to_string(frame).unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();
    }

    async fn send_raw(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).await.unwrap();
        self.writer.flush().await.unwrap();
    }

    /// The next frame, or `None` if nothing arrives within [`WAIT`] or the
    /// connection closes.
    async fn recv(&mut self) -> Option<UpdaterToTun> {
        self.recv_timeout(WAIT).await
    }

    /// Reads one line and parses it as an `UpdaterToTun`, or `None` if
    /// nothing arrives within `dur` or the connection closes. A `dur` other
    /// than [`WAIT`] is a window in which nothing should arrive. Read and
    /// decode errors fail explicitly rather than looking like silence.
    async fn recv_timeout(&mut self, dur: Duration) -> Option<UpdaterToTun> {
        match self.receive(dur).await.expect("reading an updater frame") {
            ReceiveOutcome::Frame(frame) => Some(frame),
            ReceiveOutcome::TimedOut | ReceiveOutcome::Closed => None,
        }
    }

    async fn receive(&mut self, dur: Duration) -> Result<ReceiveOutcome, String> {
        let mut line = String::new();
        match tokio::time::timeout(dur, self.reader.read_line(&mut line)).await {
            Ok(Ok(0)) => Ok(ReceiveOutcome::Closed),
            Ok(Ok(_)) => serde_json::from_str(line.trim())
                .map(ReceiveOutcome::Frame)
                .map_err(|error| format!("decoding updater frame: {error}; line: {line:?}")),
            Ok(Err(error)) => Err(format!("reading updater frame: {error}; line: {line:?}")),
            Err(_) => Ok(ReceiveOutcome::TimedOut),
        }
    }

    /// Whether the connection closed within [`WAIT`] (a clean EOF) — what a
    /// client sees after this module refuses a malformed line.
    async fn closed(&mut self) -> bool {
        let mut buf = [0u8; 1];
        use tokio::io::AsyncReadExt as _;
        matches!(
            tokio::time::timeout(WAIT, self.reader.read(&mut buf)).await,
            Ok(Ok(0))
        )
    }
}

/// EOF is a closed transport, not evidence that a live one stayed silent.
#[tokio::test]
async fn client_reports_eof_as_closed() {
    let (stream, peer) = UnixStream::pair().unwrap();
    let mut client = Client::from_stream(stream);
    drop(peer);
    assert!(matches!(
        client.receive(WAIT).await,
        Ok(ReceiveOutcome::Closed)
    ));
}

/// A malformed frame retains both the actual line and its decode reason.
#[tokio::test]
async fn client_reports_invalid_frame_as_error() {
    let (stream, mut peer) = UnixStream::pair().unwrap();
    let mut client = Client::from_stream(stream);
    let line = "{invalid updater frame}\n";
    peer.write_all(line.as_bytes()).await.unwrap();
    let error = client.receive(WAIT).await.expect_err("invalid JSON");
    assert!(error.contains(line.trim_end()), "{error}");
    assert!(error.contains("key must be a string"), "{error}");
}

/// Spawns a real `serve_card_with_config_and_gate` on a fresh Unix socket inside its
/// own temp directory, returning the connectable path. The server task is
/// left running for the test's own runtime to tear down at teardown.
async fn spawn_server(store: std::sync::Arc<Store>, config: CardConfig) -> PathBuf {
    // `serve_card_with_config` is `pub(crate)` (not reachable from an
    // integration test, a separate crate) precisely so `main.rs` cannot
    // accidentally rewire through it and lose the shared cross-socket gate
    // — see that function's own doc comment. Every test using this helper
    // wants a private, unshared gate anyway (nothing here also drives a
    // real `stage.sock`), so this calls the `pub` `_and_gate` entry point
    // directly with a fresh one, exactly what the private function itself
    // would have done.
    spawn_server_with_gate(
        store,
        config,
        std::sync::Arc::new(std::sync::Mutex::new(())),
    )
    .await
}

/// Like [`spawn_server`], but takes an externally supplied cross-socket
/// gate — for tests that need `card.sock` and `stage.sock` to genuinely
/// share one, the way `main.rs` wires them in production
/// (`serve_card_with_config_and_gate`/`stage::serve_stage_with_config_and_gate`).
async fn spawn_server_with_gate(
    store: std::sync::Arc<Store>,
    config: CardConfig,
    cross_socket_gate: std::sync::Arc<std::sync::Mutex<()>>,
) -> PathBuf {
    spawn_server_with_gate_and_handle(store, config, cross_socket_gate)
        .await
        .0
}

/// Retains the accept-loop task only; connections and blocking producers
/// spawned by that loop have independent lifetimes.
async fn spawn_server_with_gate_and_handle(
    store: std::sync::Arc<Store>,
    config: CardConfig,
    cross_socket_gate: std::sync::Arc<std::sync::Mutex<()>>,
) -> (PathBuf, tokio::task::JoinHandle<()>) {
    let dir = card_scratch_in("../../tmp").keep();
    // Integration tests run from the crate; keep the bind path short in worktrees.
    let path = Path::new("../../tmp")
        .join(dir.file_name().unwrap())
        .join("card.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let root = std::sync::Arc::new(idle_root_slot(&store));
    let handle = tokio::spawn(tunel_updated::card::serve_card_with_config_and_gate(
        store,
        listener,
        config,
        cross_socket_gate,
        root,
    ));
    (path, handle)
}

/// Spawns a real `stage.sock` server sharing `cross_socket_gate` with a
/// `card.sock` server started via [`spawn_server_with_gate`] — the other
/// half of `main.rs`'s production wiring.
async fn spawn_stage_server_with_gate(
    store: std::sync::Arc<Store>,
    cross_socket_gate: std::sync::Arc<std::sync::Mutex<()>>,
) -> PathBuf {
    let dir = tempfile::tempdir().unwrap();
    let path = Box::leak(Box::new(dir)).path().join("stage.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let root = std::sync::Arc::new(idle_root_slot(&store));
    tokio::spawn(tunel_updated::stage::serve_stage_with_config_and_gate(
        store,
        listener,
        tunel_updated::stage::StageConfig::default(),
        cross_socket_gate,
        root,
    ));
    path
}

/// A root slot over `store` whose unit never reads active, for the deploy
/// tests here: no root request is ever made, so no deploy is ever refused
/// for one. Root requests have their own tests (`tests/root.rs`).
fn idle_root_slot(store: &std::sync::Arc<Store>) -> tunel_updated::root::RootSlot {
    struct Idle;
    impl tunel_updated::root::RootRunner for Idle {
        fn run(
            &self,
            _: &[String],
            _: &str,
            _: Duration,
        ) -> anyhow::Result<tunel_updated::root::RunOutput> {
            Ok(tunel_updated::root::RunOutput::default())
        }
        fn active(&self) -> bool {
            false
        }
    }
    tunel_updated::root::RootSlot::new(
        std::sync::Arc::clone(store),
        std::sync::Arc::new(Idle),
        tunel_updated::root::RootConfig::default(),
    )
}

/// Stands in for `systemctl`: records each restart's label in order, and
/// fails the labels named in `fail` (each once). Touches no unit.
#[derive(Default)]
struct FakeRestarter {
    calls: Mutex<Vec<String>>,
    fail: Mutex<Vec<String>>,
    /// A label whose restart takes this long before it succeeds.
    slow: Option<(String, Duration)>,
}

impl FakeRestarter {
    fn slow(label: &str, takes: Duration) -> Self {
        Self {
            slow: Some((label.to_string(), takes)),
            ..Self::default()
        }
    }
    fn failing(labels: &[&str]) -> Self {
        Self {
            calls: Mutex::default(),
            fail: Mutex::new(labels.iter().map(|s| s.to_string()).collect()),
            slow: None,
        }
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl Restarter for FakeRestarter {
    fn restart(&self, label: &str, _command: &[String], limit: Duration) -> anyhow::Result<()> {
        self.calls.lock().unwrap().push(label.to_string());
        if let Some((slow, takes)) = &self.slow {
            if slow == label {
                proto::testing::window(*takes, "a restart that is still running");
            }
        }
        let mut fail = self.fail.lock().unwrap();
        if let Some(i) = fail.iter().position(|l| l == label) {
            fail.remove(i);
            anyhow::bail!("did not finish within {} seconds", limit.as_secs());
        }
        Ok(())
    }
    fn manager_answers(&self) -> bool {
        true
    }
}

fn short_config(bin_dir: PathBuf, pwa_dir: PathBuf) -> CardConfig {
    config_with(
        bin_dir,
        pwa_dir,
        std::sync::Arc::new(FakeRestarter::default()),
    )
}

fn config_with(
    bin_dir: PathBuf,
    pwa_dir: PathBuf,
    restarter: std::sync::Arc<FakeRestarter>,
) -> CardConfig {
    CardConfig {
        poll_interval: Duration::from_millis(50),
        response_min_interval: Duration::from_millis(1),
        response_now: std::sync::Arc::new(Instant::now),
        max_line_bytes: 4096,
        bin_dir,
        pwa_dir,
        clock: std::sync::Arc::new(SystemClock),
        restarter,
        operator: tunel_updated::install::Operator::parse("alice").unwrap(),
    }
}

// -------------------------------------------------------- required tests
// (named directly by the task brief's own failing-state text)

/// Property: a `TunToUpdater::Enroll` produces exactly one
/// `UpdaterToTun::Fingerprint`, addressed to the enrolling `device_id` and
/// echoing its `nonce` — and no `Card`.
///
/// Mutation: in `card::handle_enroll`, after sending the `Fingerprint`, also
/// send `current_publishable_state(&store)` if it is `Some` (simulating a
/// bug where enrolling accidentally re-triggers a state resend). Run: with
/// a stage pending, this test's `assert!(client.recv_timeout(..).await.
/// is_none())` fails because a `Card` frame arrives where none should.
#[tokio::test]
async fn enroll_produces_exactly_one_fingerprint_and_no_card() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    // A pending stage exists too, so a wrongly-sent extra frame would be a
    // Card, not merely an absence of one to accidentally satisfy the test.
    stage_meta(&store, &fresh_id(), &hex::encode([0xab; 32]), far_future());

    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let socket = spawn_server(
        store,
        short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf()),
    )
    .await;

    let mut client = Client::connect(&socket).await;
    // The connection's own initial-state Card arrives first, unconditionally
    // (see the "fresh connection" test below) — drain it before enrolling so
    // it is not mistaken for a consequence of the Enroll frame itself.
    let initial = client.recv().await;
    assert!(matches!(initial, Some(UpdaterToTun::Card(_))));

    client
        .send(&TunToUpdater::Enroll {
            device_id: "phone-1".to_string(),
            deploy_pub: hex::encode(
                SigningKey::generate(&mut rand::rngs::OsRng)
                    .verifying_key()
                    .as_bytes(),
            ),
            nonce: "nonce-123".to_string(),
        })
        .await;

    let reply = client.recv().await.expect("a Fingerprint reply");
    match reply {
        UpdaterToTun::Fingerprint {
            device_id,
            fingerprint,
            nonce,
        } => {
            assert_eq!(device_id, "phone-1");
            assert_eq!(nonce, "nonce-123");
            assert_eq!(
                fingerprint.len(),
                8,
                "fingerprint should be 8 hex chars: {fingerprint:?}"
            );
        }
        other => panic!("expected Fingerprint, got {other:?}"),
    }

    // And nothing else — in particular no Card — follows within a window
    // comfortably longer than the poll interval.
    let extra = client.recv_timeout(Duration::from_millis(300)).await;
    assert!(extra.is_none(), "expected no further frame, got {extra:?}");
}

/// Property: a fresh connection is sent the pending `DeployCard` as the very
/// first thing, before it sends anything itself — this is what makes
/// `tunneld`'s own restart (the last step of a successful install) not lose
/// the phone's view of a still-pending stage, since `tunneld` reconnects with
/// no memory of anything. Modeled here as an actual restart: stage through
/// one `Store` handle, drop it (releasing the store's exclusive lock, the
/// same release a process exit performs), reopen a second `Store` on the
/// same directory, and only then serve and connect.
///
/// Mutation (performed and reverted; see the task report): in
/// `card::handle_connection`, delete the block that sends `initial` before
/// starting the poller and the read loop. Run: this test's `initial` receive
/// times out (`recv_timeout` returns `None`) instead of yielding the
/// expected `Card` — exactly the "restart-loses-the-card defect" the brief
/// names. Reverted after confirming the failure.
#[tokio::test]
async fn a_fresh_connection_with_a_stage_pending_is_sent_the_card_first_surviving_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let request_id = fresh_id();
    let sha256 = hex::encode([0xcd; 32]);
    {
        let store = Store::open(dir.path()).unwrap();
        stage_meta(&store, &request_id, &sha256, far_future());
        // `store` drops here, releasing the whole-directory lock — the same
        // release a process exit performs.
    }

    // A fresh `Store::open` on the same directory: what a restarted process
    // does, with no memory of the pending stage beyond what is on disk.
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let socket = spawn_server(
        store,
        short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf()),
    )
    .await;

    let mut client = Client::connect(&socket).await;
    let first = client
        .recv()
        .await
        .expect("the pending card must be sent first");
    match first {
        UpdaterToTun::Card(card) => {
            assert_eq!(card.request_id, request_id);
            assert_eq!(card.bundle_sha256, sha256);
        }
        other => panic!("expected Card, got {other:?}"),
    }
}

// ------------------------------------------------------- adversarial tests

/// Property: even a connection that reached `card.sock` (standing in for the
/// misconfigured-permission case a resident's own process cannot reproduce
/// here, since a test cannot create the real `tunneld` system group) cannot
/// force an install without a validly signed `Response` — `verify_deploy`'s
/// own signature check is what actually gates it, not the socket. A garbage
/// payload is refused, the pending stage is untouched, and nothing is
/// installed.
///
/// Mutation: in `card::run_response`, delete the `match verify::verify_deploy
/// (store, &payload) { Ok(v) => v, Err(err) => { ...; return; } }` guard and
/// fall through to installing unconditionally. Run: this test's assertion
/// that `store.pending()` is still `Some` after the forged Response fails,
/// since the (unverified) bundle would be consumed regardless.
///
/// The refusal also carries the outstanding failed-rollback flag. Mutation:
/// in `card::refusal_shell`, set `outstanding_rollback_failure: false`. Run:
/// that assertion fails.
#[tokio::test]
async fn a_forged_response_cannot_install_without_a_valid_signature() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    let meta = stage_real_bundle(&store_owned, "forged");
    // A failed rollback is outstanding: even a refusal must carry it.
    store_owned
        .write_rollback_failed_flag(&RollbackFailedFlag {
            request_id: "earlier".to_string(),
            serial: 1,
            detail: None,
        })
        .unwrap();
    let store = std::sync::Arc::new(store_owned);

    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let socket = spawn_server(
        std::sync::Arc::clone(&store),
        short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf()),
    )
    .await;

    let mut client = Client::connect(&socket).await;
    let _initial = client.recv().await; // the Card

    // No pinned signer exists at all -- an unenrolled, un-promoted attacker
    // key, or pure noise, either way nothing verifies.
    let forged_key = SigningKey::generate(&mut rand::rngs::OsRng);
    let payload = signed_payload(&meta, store.peek_next_serial().unwrap(), &forged_key);
    client
        .send(&TunToUpdater::Response {
            device_id: "resident-shaped-caller".to_string(),
            payload,
        })
        .await;

    let reply = client.recv().await.expect("a Result reply, refusing");
    match reply {
        UpdaterToTun::Result(result) => {
            assert_eq!(result.outcome, DeployOutcome::Refused);
            assert!(
                result.outstanding_rollback_failure,
                "a refusal carries the failed-rollback flag like every other result"
            );
        }
        other => panic!("expected Result, got {other:?}"),
    }

    assert!(
        store.pending().is_some(),
        "the pending stage must be untouched by an unsigned Response"
    );
    assert!(
        !bin_dir.path().join("tunneld").exists(),
        "nothing must have been installed"
    );
    let entries = store.log_entries().unwrap();
    assert!(
        entries.iter().all(|e| e.event != LogEvent::Installed),
        "no Installed entry may exist: {entries:?}"
    );
}

/// Property: a line that does not parse as JSON ends the connection rather
/// than being tolerated or crashing the server — and the server keeps
/// serving other connections afterward.
///
/// Mutation: in `card::read_loop`, change the `Err(err) => { ...; return; }`
/// arm of the `serde_json::from_str` match to `Err(_) => continue` (silently
/// skip a bad line and keep reading). Run: `closed_within` below returns
/// `false` instead of `true`, since the connection stays open waiting for
/// more input instead of closing.
#[tokio::test]
async fn a_malformed_frame_closes_the_connection_and_the_server_keeps_serving() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let socket = spawn_server(
        std::sync::Arc::clone(&store),
        short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf()),
    )
    .await;

    let mut client = Client::connect(&socket).await;

    client.send_raw(b"this is not json at all\n").await;
    assert!(
        client.closed().await,
        "a malformed frame must close the connection"
    );

    // The server itself is unharmed: a fresh connection still works.
    let mut second = Client::connect(&socket).await;
    second
        .send(&TunToUpdater::Enroll {
            device_id: "phone-2".to_string(),
            deploy_pub: hex::encode(
                SigningKey::generate(&mut rand::rngs::OsRng)
                    .verifying_key()
                    .as_bytes(),
            ),
            nonce: "n2".to_string(),
        })
        .await;
    let reply = second.recv().await;
    assert!(
        matches!(reply, Some(UpdaterToTun::Fingerprint { .. })),
        "the server must still be serving new connections: got {reply:?}"
    );
}

/// Property: a line longer than the configured cap, with no newline, closes
/// the connection rather than buffering indefinitely.
///
/// Mutation: in `card::read_loop`, change `.take(shared.config.max_line_bytes
/// + 1)` to `.take(u64::MAX)` (an effectively unbounded read). Run: this
/// test's oversized line (which never sends a newline) would then hang the
/// connection open waiting for one that never arrives, and `closed_within`
/// times out and returns `false`.
#[tokio::test]
async fn an_oversized_line_closes_the_connection() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let mut config = short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf());
    config.max_line_bytes = 64;
    let socket = spawn_server(std::sync::Arc::clone(&store), config).await;

    let mut client = Client::connect(&socket).await;

    let oversized = vec![b'a'; 4096]; // no trailing newline
    client.send_raw(&oversized).await;

    assert!(
        client.closed().await,
        "an oversized line with no newline must close the connection"
    );
}

/// Property: a `Response` arriving faster than `response_min_interval` is
/// refused before `verify_deploy` (and its `log.jsonl` write) is ever
/// reached — see the module doc's "Bounding what a connection can make
/// this process log" section. Only one `Refused` entry
/// lands in the log while monotonic time is held fixed across two
/// `Response` frames. An enrollment reply proves the second was processed;
/// advancing by the interval admits a third response and log entry.
///
/// Mutation: bypass `admit_response` in `card::handle_response`. The second
/// response reaches `verify_deploy`, so a refusal arrives before the
/// enrollment fingerprint and another `Refused` entry lands in the log.
#[tokio::test]
async fn a_response_faster_than_the_minimum_interval_is_refused_before_touching_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let deploy_pub = hex::encode(
        SigningKey::generate(&mut rand::rngs::OsRng)
            .verifying_key()
            .as_bytes(),
    );
    let fingerprint = store.trust_candidate(&deploy_pub).unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let mut config = short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf());
    config.response_min_interval = Duration::from_millis(500);
    let interval = config.response_min_interval;
    let response_now = std::sync::Arc::new(Mutex::new(Instant::now()));
    let clock = std::sync::Arc::clone(&response_now);
    config.response_now = std::sync::Arc::new(move || *clock.lock().unwrap());
    let socket = spawn_server(std::sync::Arc::clone(&store), config).await;

    let mut client = Client::connect(&socket).await;

    let garbage = json!({"action": "deploy", "request_id": "x", "bundle_sha256": "y", "serial": 0, "deploy_sig": "z"});
    client
        .send(&TunToUpdater::Response {
            device_id: "d".to_string(),
            payload: garbage.clone(),
        })
        .await;
    let first_reply = client.recv().await;
    assert!(matches!(first_reply, Some(UpdaterToTun::Result(_))));

    // Keep monotonic time fixed until the second response is processed.
    client
        .send(&TunToUpdater::Response {
            device_id: "d".to_string(),
            payload: garbage.clone(),
        })
        .await;
    let nonce = fresh_id();
    client
        .send(&TunToUpdater::Enroll {
            device_id: "d".to_string(),
            deploy_pub,
            nonce: nonce.clone(),
        })
        .await;
    // Re-enrolling this existing candidate adds no durable write. Its reply
    // follows the second response on this connection without a silence window.
    match client.receive(WAIT).await.expect("enrollment barrier") {
        ReceiveOutcome::Frame(frame) => assert_eq!(
            frame,
            UpdaterToTun::Fingerprint {
                device_id: "d".to_string(),
                fingerprint,
                nonce,
            },
            "a rate-limited Response must produce no reply before the enrollment fingerprint"
        ),
        other => panic!("expected the enrollment fingerprint, got {other:?}"),
    }

    let entries = store.log_entries().unwrap();
    assert_eq!(
        entries.len(),
        1,
        "only the first Response should have reached verify_deploy/log.jsonl: {entries:?}"
    );

    *response_now.lock().unwrap() += interval;
    client
        .send(&TunToUpdater::Response {
            device_id: "d".to_string(),
            payload: garbage,
        })
        .await;
    match client.receive(WAIT).await.expect("response after expiry") {
        ReceiveOutcome::Frame(UpdaterToTun::Result(result)) => {
            assert_eq!(result.outcome, DeployOutcome::Refused);
        }
        other => panic!("expected a refusal after the interval elapsed, got {other:?}"),
    }
    let entries = store.log_entries().unwrap();
    assert_eq!(
        entries.len(),
        2,
        "the third Response must reach verify_deploy after the interval elapses: {entries:?}"
    );
}

/// Property: a valid approval installs under the watchdog — the live build
/// is copied aside, `tunel-cp` then `tunneld` restart, and only after both
/// does the connection receive `awaiting_commit`, carrying the bundle's own
/// build id. `Installed` is **not** in the log yet: that waits for a device.
///
/// Mutation: in `Watchdog::install_holding_gate`, append `Installed` just
/// before the phase moves to `awaiting`. Run: the "no Installed yet"
/// assertion fails.
#[tokio::test]
async fn a_valid_response_installs_restarts_in_order_then_publishes_awaiting_commit() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store_owned, &hex::encode(key.verifying_key().as_bytes()));
    let meta = stage_real_bundle(&store_owned, "happy-path");
    let store = std::sync::Arc::new(store_owned);

    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    std::fs::write(bin_dir.path().join("tunneld"), b"tunneld-live").unwrap();
    let restarter = std::sync::Arc::new(FakeRestarter::default());
    let mut config = config_with(
        bin_dir.path().to_path_buf(),
        pwa_dir.path().to_path_buf(),
        std::sync::Arc::clone(&restarter),
    );
    // The poller would also publish `awaiting_commit` from the state file;
    // a long interval makes a pass here mean the install path published it.
    config.poll_interval = Duration::from_secs(60);
    let socket = spawn_server(std::sync::Arc::clone(&store), config).await;

    let mut client = Client::connect(&socket).await;
    let _initial = client.recv().await; // the Card

    let serial = store.peek_next_serial().unwrap();
    client
        .send(&TunToUpdater::Response {
            device_id: "phone-1".to_string(),
            payload: signed_payload(&meta, serial, &key),
        })
        .await;

    let reply = client.recv().await.expect("a Result reply");
    match &reply {
        UpdaterToTun::Result(result) => {
            assert_eq!(result.outcome, DeployOutcome::AwaitingCommit);
            assert_eq!(result.request_id, meta.request_id);
            assert_eq!(
                result.candidate_build.as_deref(),
                Some("tunel-shell-0123456789ab")
            );
        }
        other => panic!("expected Result, got {other:?}"),
    }
    assert_eq!(restarter.calls(), vec!["tunel-cp", "tunneld"]);

    assert_eq!(
        std::fs::read(bin_dir.path().join("tunneld")).unwrap(),
        b"tunneld-happy-path"
    );
    assert_eq!(
        std::fs::read(store.previous_dir().join("bin/tunneld")).unwrap(),
        b"tunneld-live",
        "the live binary must have been copied aside first"
    );
    assert!(pwa_dir.path().join("app.js").exists());

    let entries = store.log_entries().unwrap();
    assert!(
        !entries.iter().any(|e| e.event == LogEvent::Installed),
        "Installed waits for a device's commit: {entries:?}"
    );
    let state = store.watchdog_state().unwrap().expect("watchdog.json");
    assert_eq!(state.phase, WatchdogPhase::Awaiting);
}

/// A minimal smoke test for `serve_card_with_config_and_gate` itself
/// (`spawn_server_with_gate`) — the production entry point `main.rs` uses to
/// share one cross-socket gate with `stage.sock`. Every other `card.sock`
/// test in this file uses the private-gate `serve_card_with_config`, so
/// without this, the `_and_gate` variant would have no coverage of its own
/// beyond compiling. Just proves the server still speaks the ordinary
/// protocol correctly when constructed this way: `Enroll` -> exactly one
/// `Fingerprint`.
#[tokio::test]
async fn serve_card_with_config_and_gate_speaks_the_ordinary_protocol() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let cross_socket_gate = std::sync::Arc::new(std::sync::Mutex::new(()));
    let socket = spawn_server_with_gate(
        std::sync::Arc::clone(&store),
        short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf()),
        cross_socket_gate,
    )
    .await;

    let mut client = Client::connect(&socket).await;
    client
        .send(&TunToUpdater::Enroll {
            device_id: "phone-gate".to_string(),
            deploy_pub: hex::encode(
                SigningKey::generate(&mut rand::rngs::OsRng)
                    .verifying_key()
                    .as_bytes(),
            ),
            nonce: "n-gate".to_string(),
        })
        .await;
    let reply = client.recv().await;
    assert!(
        matches!(reply, Some(UpdaterToTun::Fingerprint { .. })),
        "expected Fingerprint, got {reply:?}"
    );
}

/// The stage-side gate test above proves nothing about
/// `card.sock`'s own half: mutating `serve_card_with_config_and_gate` to
/// build a private, unshared gate instead of storing the one it was passed
/// left the whole suite green, because no test actually started a real card
/// server through that entry point and drove a `Response` far enough to
/// acquire its gate. This test is the missing symmetric half — proof that
/// `card::Shared::install_gate` really is the externally supplied `Arc`, not
/// merely documented to be.
///
/// A `spawn_blocking` closure holds `cross_socket_gate` directly (no
/// subprocess, no timing-sensitive install duration to get right — the same
/// choice the stage-side test above made and for the same reason: no
/// dependency on a real install's own pace). A real, correctly signed
/// `Response` is sent over a real `card.sock` connection built through
/// `serve_card_with_config_and_gate`; the test asserts no reply arrives
/// while the gate is held externally, then that one arrives promptly once
/// released.
///
/// Mutation (performed and reverted; see the task report): in
/// `card::serve_card_with_config_and_gate`, replace the `install_gate:
/// cross_socket_gate` field with `install_gate: Arc::new(std::sync::Mutex::
/// new(()))` (silently building a private gate instead of storing the
/// supplied one — exactly the "rewiring production through the wrong entry
/// point" that leaves no test to catch it). Run: the
/// Response is processed immediately despite this test's external holder
/// still owning `cross_socket_gate`, so a reply arrives well inside the
/// "must not reply yet" window and the first assertion fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn card_response_is_blocked_by_the_cross_socket_gate_until_released() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store_owned, &hex::encode(key.verifying_key().as_bytes()));
    let meta = stage_real_bundle(&store_owned, "card-gate-block");
    let store = std::sync::Arc::new(store_owned);
    let cross_socket_gate = std::sync::Arc::new(std::sync::Mutex::new(()));

    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let mut config = short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf());
    config.poll_interval = Duration::from_secs(60); // isolate from the poller
    let socket = spawn_server_with_gate(
        std::sync::Arc::clone(&store),
        config,
        std::sync::Arc::clone(&cross_socket_gate),
    )
    .await;

    // Hold the gate externally, exactly as `stage.sock`'s `handle_cancel`
    // or another in-flight `run_response` would.
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let (acquired_tx, acquired_rx) = std::sync::mpsc::channel::<()>();
    let held_gate = std::sync::Arc::clone(&cross_socket_gate);
    let holder = tokio::task::spawn_blocking(move || {
        let _guard = held_gate.lock().unwrap_or_else(|e| e.into_inner());
        acquired_tx.send(()).unwrap();
        let _ = release_rx.recv();
    });
    acquired_rx
        .recv_timeout(WAIT)
        .expect("the holder takes the gate");

    let serial = store.peek_next_serial().unwrap();
    let payload = signed_payload(&meta, serial, &key);
    let mut client = Client::connect(&socket).await;
    let _initial = client.recv().await; // the pending Card
    client
        .send(&TunToUpdater::Response {
            device_id: "phone-1".to_string(),
            payload,
        })
        .await;

    // No reply yet -- `run_response` cannot even have started while the
    // gate is held externally.
    let reply = client.recv_timeout(Duration::from_millis(300)).await;
    assert!(
        reply.is_none(),
        "run_response must not have started while an external holder owned the shared gate, \
         got {reply:?}"
    );

    release_tx.send(()).unwrap();
    holder.await.unwrap();

    let reply = client
        .recv()
        .await
        .expect("a reply once the gate is released");
    assert!(
        matches!(reply, UpdaterToTun::Result(_)),
        "expected a Result once the gate was released, got {reply:?}"
    );
}

/// Replaces an earlier, purely observational version of this test that a
/// version that would have held under many
/// broken implementations" — 15 probabilistic attempts rarely land inside
/// the narrow internal window `Store::consume_pending`'s own doc comment
/// names (between moving the bundle and removing its `.meta`), so a pass
/// there proved little.
///
/// **Also replaces this test's own first draft**, which raced a real
/// `Response` (driving a real, subprocess-based install through a fake
/// `systemctl`) against a real `cancel` and compared completion order by
/// timestamp. That version was found flaky in this environment for a reason
/// unrelated to the property under test: exec'ing a just-written script from
/// a `tokio::task::spawn_blocking` thread intermittently raced a "No such
/// file" from the shell's own shebang re-exec, well after the file was
/// durably on disk (an identical write-chmod-exec sequence run 50 times in
/// a tight bash loop, no tokio involved, never reproduced it — isolated to
/// this crate's own heavily multi-threaded test harness). Chasing that
/// exec-layer flake further would have tested this environment, not the
/// gate.
///
/// This version proves the same property — `card.sock`'s `Shared::
/// install_gate` and `stage.sock`'s `Shared::cross_socket_gate` are the same
/// lock — deterministically and without a subprocess anywhere: a
/// `spawn_blocking` closure holds `cross_socket_gate` directly (exactly the
/// way `run_response` holds it for its whole verify -> mint -> consume ->
/// install sequence), a real `cancel` is sent on a real `stage.sock` naming
/// a real pending stage, and the test asserts the cancel's own task has
/// *not* completed while the gate is held, then completes promptly once it
/// is released.
///
/// Mutation (performed and reverted; see the task report): construct the
/// `stage.sock` server with a *fresh*, unshared gate
/// (`spawn_stage_server_with_gate(store, Arc::new(Mutex::new(())))`) instead
/// of the `cross_socket_gate` this test's holder task uses. Run: the `cancel`
/// completes almost immediately (`cancel.is_finished()` is already `true`
/// well before the gate is ever released), and the
/// `assert!(!cancel.is_finished(), ...)` fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_is_blocked_by_the_cross_socket_gate_for_the_whole_install() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    let request_id = fresh_id();
    stage_meta(
        &store_owned,
        &request_id,
        &hex::encode([0xab; 32]),
        far_future(),
    );
    let store = std::sync::Arc::new(store_owned);
    let cross_socket_gate = std::sync::Arc::new(std::sync::Mutex::new(()));

    let stage_socket = spawn_stage_server_with_gate(
        std::sync::Arc::clone(&store),
        std::sync::Arc::clone(&cross_socket_gate),
    )
    .await;

    // Hold the gate on a blocking-pool thread, exactly the shape
    // `run_response` holds `Shared::install_gate` for its whole sequence —
    // proving `handle_cancel` genuinely waits on the *same* lock, without
    // depending on a real, timing-sensitive subprocess install to create the
    // window (see this test's own doc comment for why that approach was
    // replaced).
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let (acquired_tx, acquired_rx) = std::sync::mpsc::channel::<()>();
    let held_gate = std::sync::Arc::clone(&cross_socket_gate);
    let holder = tokio::task::spawn_blocking(move || {
        let _guard = held_gate.lock().unwrap_or_else(|e| e.into_inner());
        acquired_tx.send(()).unwrap();
        let _ = release_rx.recv(); // block here until the test lets go
    });
    acquired_rx
        .recv_timeout(WAIT)
        .expect("the holder takes the gate");

    let cancel_socket = stage_socket.clone();
    let request_id2 = request_id.clone();
    let cancel = tokio::spawn(async move {
        let stream = UnixStream::connect(&cancel_socket).await.unwrap();
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let header = format!("{{\"verb\":\"cancel\",\"request_id\":\"{request_id2}\"}}\n");
        write_half.write_all(header.as_bytes()).await.unwrap();
        write_half.flush().await.unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        line
    });

    // The cancel must not have completed yet — well after enough time for
    // an unblocked cancel to have finished many times over.
    window_async(
        Duration::from_millis(200),
        "an unblocked cancel would finish",
    )
    .await;
    assert!(
        !cancel.is_finished(),
        "the cancel completed while the cross-socket gate was still held — it must have been          blocked waiting for it"
    );

    // Release the gate; the cancel must now complete promptly.
    release_tx.send(()).unwrap();
    holder.await.unwrap();

    let reply = tokio::time::timeout(WAIT, cancel)
        .await
        .expect("the cancel must complete promptly once the gate is released")
        .unwrap();
    let ack: serde_json::Value = serde_json::from_str(reply.trim()).unwrap();
    assert_eq!(ack["ok"], serde_json::Value::Bool(true));
    assert_eq!(ack["cleared"], serde_json::Value::Bool(true));
}

/// Property: cancelling the pending stage over `stage.sock` tells a connected
/// phone (over `card.sock`) that the card is gone, in a `withdrawn` result
/// naming the cancelled request. Without it the phone keeps the card until
/// something else replaces it. Mutation: drop the `publish_withdrawn` call in
/// `handle_cancel`.
#[tokio::test]
async fn a_cancelled_stage_is_withdrawn_from_a_connected_phone() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    let request_id = fresh_id();
    stage_meta(
        &store_owned,
        &request_id,
        &hex::encode([0xab; 32]),
        far_future(),
    );
    let store = std::sync::Arc::new(store_owned);
    let gate = std::sync::Arc::new(std::sync::Mutex::new(()));
    let root = std::sync::Arc::new(idle_root_slot(&store));

    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let cdir = tempfile::tempdir().unwrap();
    let card_path = Box::leak(Box::new(cdir)).path().join("card.sock");
    let listener = tokio::net::UnixListener::bind(&card_path).unwrap();
    tokio::spawn(tunel_updated::card::serve_card_with_config_and_gate(
        std::sync::Arc::clone(&store),
        listener,
        short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf()),
        std::sync::Arc::clone(&gate),
        std::sync::Arc::clone(&root),
    ));
    let sdir = tempfile::tempdir().unwrap();
    let stage_path = Box::leak(Box::new(sdir)).path().join("stage.sock");
    let listener = tokio::net::UnixListener::bind(&stage_path).unwrap();
    tokio::spawn(tunel_updated::stage::serve_stage_with_config_and_gate(
        std::sync::Arc::clone(&store),
        listener,
        tunel_updated::stage::StageConfig::default(),
        gate,
        root,
    ));

    let mut client = Client::connect(&card_path).await;
    match client.recv().await.expect("the card first") {
        UpdaterToTun::Card(card) => assert_eq!(card.request_id, request_id),
        other => panic!("expected Card, got {other:?}"),
    }

    let stream = UnixStream::connect(&stage_path).await.unwrap();
    let (read_half, mut write_half) = stream.into_split();
    let header = format!("{{\"verb\":\"cancel\",\"request_id\":\"{request_id}\"}}\n");
    write_half.write_all(header.as_bytes()).await.unwrap();
    let mut line = String::new();
    BufReader::new(read_half)
        .read_line(&mut line)
        .await
        .unwrap();
    assert!(line.contains("\"cleared\":true"), "cancel answered: {line}");

    match client.recv().await.expect("a withdrawal after the cancel") {
        UpdaterToTun::Result(r) => {
            assert_eq!(r.request_id, request_id);
            assert_eq!(r.outcome, DeployOutcome::Withdrawn);
        }
        other => panic!("expected a withdrawn Result, got {other:?}"),
    }
}

/// Property: once `run_response`'s `spawn_blocking` closure has actually
/// started running, dropping the Tokio runtime it is running on — standing
/// in for `main.rs`'s shutdown (see that module's own doc, "Shutdown") —
/// blocks until that closure finishes, rather than truncating it partway.
///
/// **This is a narrower guarantee than "any signal arriving mid-`Response`
/// is safe", and a standalone probe (kept out of this crate; see the task
/// report) proved the narrower line precisely**: an ordinary spawned async
/// task that has *not yet* reached its own `spawn_blocking` call when the
/// runtime is dropped is simply cancelled, never runs that call at all, and
/// leaves no trace — only a `spawn_blocking` closure already executing on a
/// blocking-pool thread is waited for. This test is deliberately built to
/// hit the second case, not the first: it polls `store.log_entries()` until
/// the `Approved` entry appears (written from deep inside `verify_deploy`,
/// itself called from inside `run_response`'s `spawn_blocking` closure) —
/// proof the closure has actually started — before dropping the runtime, so
/// this test does not (and structurally cannot) claim anything about the
/// narrower async-dispatch window before that point. See `main.rs`'s own
/// "Shutdown" section, corrected to state the same narrower line.
///
/// Mutation: this test is itself the pin for a *Tokio* guarantee this crate
/// depends on rather than a line inside `card.rs` — there is no single-line
/// mutation inside this crate that would flip it. What was checked directly
/// (the standalone probe, not this test): dropping a multi-thread `Runtime`
/// while a `spawn_blocking` closure is already running lets it finish
/// (marker file written); dropping one while an ordinary async task has not
/// yet reached its own `spawn_blocking` call does not (no marker file) —
/// the exact asymmetry this test relies on to poll for `Approved` first
/// rather than dropping unconditionally right after sending.
#[test]
fn dropping_the_runtime_after_the_blocking_install_has_started_lets_it_finish() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store_owned, &hex::encode(key.verifying_key().as_bytes()));
    let meta = stage_real_bundle(&store_owned, "shutdown");
    let store = std::sync::Arc::new(store_owned);
    let serial = store.peek_next_serial().unwrap();
    let payload = signed_payload(&meta, serial, &key);

    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    // The `tunneld` restart alone takes a while, so once `Approved` is
    // observed (early in the same blocking closure, well before either
    // restart) the closure still has real work left to do when this test
    // drops the runtime a moment later.
    let restarter = std::sync::Arc::new(FakeRestarter::slow("tunneld", Duration::from_millis(300)));

    {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        let socket = rt.block_on(spawn_server(
            std::sync::Arc::clone(&store),
            config_with(
                bin_dir.path().to_path_buf(),
                pwa_dir.path().to_path_buf(),
                std::sync::Arc::clone(&restarter),
            ),
        ));

        rt.block_on(async {
            let mut client = Client::connect(&socket).await;
            let _initial = client.recv().await;
            client
                .send(&TunToUpdater::Response {
                    device_id: "phone".to_string(),
                    payload,
                })
                .await;
            // Do NOT wait for a reply -- the point of this test is to drop
            // before the reply, not after.
        });

        // Poll (plain sync `Store` reads; no runtime needed) until the
        // blocking closure has demonstrably started -- see the doc comment
        // above for why this is the deterministic way to land in the
        // guaranteed case rather than the unguaranteed one.
        wait(
            "verify_deploy's Approved entry (the blocking closure started)",
            || {
                let entries = store.log_entries().map_err(|e| e.to_string())?;
                Ok(entries
                    .iter()
                    .any(|e| e.event == LogEvent::Approved)
                    .then_some(()))
            },
        );

        // Dropping a multi-thread Tokio runtime blocks the calling thread
        // until every `spawn_blocking` closure already running finishes on
        // its own -- proven to be true right now, since `Approved` is
        // already on record.
        drop(rt);
    }

    let state = store.watchdog_state().unwrap();
    assert_eq!(
        state.map(|s| s.phase),
        Some(WatchdogPhase::Awaiting),
        "the install must have run to completion once its blocking closure had started, \
         despite the runtime being dropped while it was still running"
    );
    assert!(bin_dir.path().join("tunneld").exists());
    assert_eq!(restarter.calls(), ["tunel-cp", "tunneld"]);
}

// ---------------------------------------------------------------- tests
// (a failed restart rolls back; a half-installed machine must not replay as
//  "nothing is happening")

/// Property: a `tunneld` restart that fails (or overruns its limit — the
/// fake reports the overrun wording) after every file step succeeded leads
/// straight to a rollback: the copy is put back, both daemons are restarted
/// again in order, the connection is told `rolled_back` with reason
/// `install_failed`, the log records `RolledBack`, and a fresh connection's
/// replay says the same.
///
/// Mutation: in `Watchdog::install_holding_gate`, ignore a restart's
/// result. Run: the reply is `awaiting_commit`, not `rolled_back`, and the
/// outcome assertion fails.
#[tokio::test]
async fn a_restart_that_fails_or_overruns_leads_straight_to_a_rollback() {
    let dir = card_scratch_in("../../tmp");
    let store_owned = Store::open(dir.path()).unwrap();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store_owned, &hex::encode(key.verifying_key().as_bytes()));
    let meta = stage_real_bundle(&store_owned, "restart-fails");
    let store = std::sync::Arc::new(store_owned);

    let bin_dir = card_scratch_in("../../tmp");
    let pwa_dir = card_scratch_in("../../tmp");
    std::fs::write(bin_dir.path().join("tunneld"), b"tunneld-live").unwrap();
    let restarter = std::sync::Arc::new(FakeRestarter::failing(&["tunneld"]));
    let mut config = config_with(
        bin_dir.path().to_path_buf(),
        pwa_dir.path().to_path_buf(),
        std::sync::Arc::clone(&restarter),
    );
    config.poll_interval = Duration::from_secs(60);
    let (socket, listener) = spawn_server_with_gate_and_handle(
        std::sync::Arc::clone(&store),
        config,
        std::sync::Arc::new(Mutex::new(())),
    )
    .await;

    let mut client = Client::connect(&socket).await;
    match client.recv().await.expect("the pending Card") {
        UpdaterToTun::Card(card) => assert_eq!(card.request_id, meta.request_id),
        other => panic!("expected the pending Card for this request, got {other:?}"),
    }
    let serial = store.peek_next_serial().unwrap();
    client
        .send(&TunToUpdater::Response {
            device_id: "phone-1".to_string(),
            payload: signed_payload(&meta, serial, &key),
        })
        .await;

    let received = client.receive(WAIT).await;
    let reply = match received {
        Ok(ReceiveOutcome::Frame(reply @ UpdaterToTun::Result(_))) => reply,
        other => {
            let listener_ended = listener.is_finished();
            let listener_join = if listener_ended {
                Some(listener.await)
            } else {
                None
            };
            // These reads take no install gate. Do not wait for a producer:
            // this is the state at the missing Result, not after it settles.
            let watchdog_state = store.watchdog_state();
            let rollback_failed_flag = store.rollback_failed_flag();
            let log_entries = store.log_entries();
            let restart_calls = match restarter.calls.try_lock() {
                Ok(calls) => format!("{calls:?}"),
                Err(error) => format!("unavailable: {error}"),
            };
            let store_path = dir.keep();
            let bin_path = bin_dir.keep();
            let pwa_path = pwa_dir.keep();
            panic!(
                "expected the rollback's Result; receive={other:?}; \
                 listener_ended={listener_ended}; listener_join={listener_join:?} \
                 (accept-loop only; detached connection/producer progress is unknown); \
                 watchdog_state={watchdog_state:?}; rollback_failed_flag={rollback_failed_flag:?}; \
                 log_entries={log_entries:?}; restart_calls={restart_calls}; \
                 preserved fixture paths: store={store_path:?}, bin={bin_path:?}, \
                 pwa={pwa_path:?}, socket={socket:?}"
            );
        }
    };
    match &reply {
        UpdaterToTun::Result(result) => {
            assert_eq!(result.outcome, DeployOutcome::RolledBack);
            assert_eq!(result.reason.as_deref(), Some(INSTALL_FAILED));
            assert!(result.message.contains("tunneld"), "{}", result.message);
        }
        other => panic!("expected Result, got {other:?}"),
    }
    assert_eq!(
        restarter.calls(),
        vec!["tunel-cp", "tunneld", "tunel-cp", "tunneld"]
    );
    assert_eq!(
        std::fs::read(bin_dir.path().join("tunneld")).unwrap(),
        b"tunneld-live",
        "the copy must have been put back"
    );
    assert!(store.watchdog_state().unwrap().is_none());
    let entries = store.log_entries().unwrap();
    assert!(entries.iter().any(|e| e.event == LogEvent::RolledBack));

    let mut second_client = Client::connect(&socket).await;
    match second_client.recv().await.expect("the replay") {
        UpdaterToTun::Result(result) => {
            assert_eq!(result.outcome, DeployOutcome::RolledBack);
            assert_eq!(result.reason.as_deref(), Some(INSTALL_FAILED));
        }
        other => panic!("expected the rollback on replay, got {other:?}"),
    }
}

/// A crash between `consume_pending` succeeding
/// and the install plan finishing (`log.jsonl` holds `Approved, Installing`
/// with no completion for that serial) must not replay as "nothing is
/// happening" to a fresh connection — the machine may be half-installed
/// right now, which is exactly the state `LogEvent::Installing` was
/// introduced to make distinguishable.
///
/// Mutation (performed and reverted; see the task report): in
/// `current_publishable_state`, delete the `LogEvent::Installing => Some(..)`
/// arm from the `find_map` closure (folding it into the `_ => None` catch-all
/// the way an earlier version did). Run: this test's `recv_timeout` times
/// out (`None`) instead of yielding a `Result`, and the `expect(..)` panics.
#[tokio::test]
async fn a_trailing_installing_with_no_completion_replays_as_a_distinguishable_result() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();

    // Simulate exactly that crash: an `Approved` entry (a real
    // verification happened) followed by `Installing` with nothing after it
    // for the same serial -- `Store::append_log` is the real, durable write
    // path `verify_deploy`/`install.rs` themselves use; this test drives it
    // directly rather than re-running a whole real install and killing the
    // process mid-flight, which is what `crate::install`'s own tests already
    // cover for the *install* half of this story.
    let request_id = fresh_id();
    let sha256 = hex::encode([0xef; 32]);
    store
        .append_log(tunel_updated::store::LogEntry {
            ts: 1,
            event: LogEvent::Approved,
            request_id: request_id.clone(),
            sha256: sha256.clone(),
            serial: Some(1),
            sig: Some("sig".to_string()),
            detail: None,
        })
        .unwrap();
    store
        .append_log(tunel_updated::store::LogEntry {
            ts: 2,
            event: LogEvent::Installing,
            request_id: request_id.clone(),
            sha256,
            serial: Some(1),
            sig: None,
            detail: None,
        })
        .unwrap();
    // No pending stage either -- `consume_pending` already ran.
    assert!(store.pending().is_none());

    let store = std::sync::Arc::new(store);
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let socket = spawn_server(
        std::sync::Arc::clone(&store),
        short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf()),
    )
    .await;

    let mut client = Client::connect(&socket).await;
    let initial = client
        .recv()
        .await
        .expect("a half-installed machine must not replay as nothing at all");
    match initial {
        UpdaterToTun::Result(result) => {
            assert_eq!(result.request_id, request_id);
            assert_eq!(result.outcome, DeployOutcome::Refused);
        }
        other => panic!("expected a distinguishable Result, got {other:?}"),
    }
}

/// The minimum inter-`Response` interval is
/// process-wide, not per-connection — reconnecting must not reset the
/// clock. Property: two `Response` frames sent on *separate* connections,
/// with monotonic time held fixed, are rate-limited exactly the way two on
/// the same connection would be: the second produces no reply and no new
/// `log.jsonl` entry. An enrollment reply proves it was processed, then
/// advancing by the interval admits a third response and log entry.
///
/// Mutation: reset `Shared::last_response_at` when a connection starts.
/// The second connection's response is admitted, so a refusal arrives
/// before the enrollment fingerprint and the log gains a second entry.
#[tokio::test]
async fn the_rate_limit_survives_a_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let deploy_pub = hex::encode(
        SigningKey::generate(&mut rand::rngs::OsRng)
            .verifying_key()
            .as_bytes(),
    );
    let fingerprint = store.trust_candidate(&deploy_pub).unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let mut config = short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf());
    config.response_min_interval = Duration::from_millis(500);
    let interval = config.response_min_interval;
    let response_now = std::sync::Arc::new(Mutex::new(Instant::now()));
    let clock = std::sync::Arc::clone(&response_now);
    config.response_now = std::sync::Arc::new(move || *clock.lock().unwrap());
    let socket = spawn_server(std::sync::Arc::clone(&store), config).await;

    let garbage = json!({
        "action": "deploy",
        "request_id": "x",
        "bundle_sha256": "y",
        "serial": 0,
        "deploy_sig": "z",
    });

    let mut first_client = Client::connect(&socket).await;
    first_client
        .send(&TunToUpdater::Response {
            device_id: "d".to_string(),
            payload: garbage.clone(),
        })
        .await;
    let first_reply = first_client.recv().await;
    assert!(matches!(first_reply, Some(UpdaterToTun::Result(_))));
    drop(first_client); // disconnect entirely

    // A brand-new connection at the same injected monotonic instant.
    let mut second_client = Client::connect(&socket).await;
    second_client
        .send(&TunToUpdater::Response {
            device_id: "d".to_string(),
            payload: garbage.clone(),
        })
        .await;
    let nonce = fresh_id();
    second_client
        .send(&TunToUpdater::Enroll {
            device_id: "d".to_string(),
            deploy_pub,
            nonce: nonce.clone(),
        })
        .await;
    // The existing candidate needs no new durable write; the matching
    // fingerprint proves the response ahead of it has been processed.
    match second_client
        .receive(WAIT)
        .await
        .expect("enrollment barrier")
    {
        ReceiveOutcome::Frame(frame) => assert_eq!(
            frame,
            UpdaterToTun::Fingerprint {
                device_id: "d".to_string(),
                fingerprint,
                nonce,
            },
            "a rate-limited Response on a fresh connection must produce no reply before the \
             enrollment fingerprint"
        ),
        other => panic!("expected the enrollment fingerprint, got {other:?}"),
    }

    let entries = store.log_entries().unwrap();
    assert_eq!(
        entries.len(),
        1,
        "reconnecting must not reset the rate limit's clock: {entries:?}"
    );

    *response_now.lock().unwrap() += interval;
    second_client
        .send(&TunToUpdater::Response {
            device_id: "d".to_string(),
            payload: garbage,
        })
        .await;
    match second_client
        .receive(WAIT)
        .await
        .expect("response after expiry")
    {
        ReceiveOutcome::Frame(UpdaterToTun::Result(result)) => {
            assert_eq!(result.outcome, DeployOutcome::Refused);
        }
        other => panic!("expected a refusal after the interval elapsed, got {other:?}"),
    }
    let entries = store.log_entries().unwrap();
    assert_eq!(
        entries.len(),
        2,
        "the third Response after reconnect must reach verify_deploy once the interval \
         elapses: {entries:?}"
    );
}

/// The empty-replay-message fix (`result_frame` always
/// supplying an explicit, non-empty message for `Installed`/`RolledBack`,
/// rather than falling back to `entry.detail.unwrap_or_default()`) had no
/// test of its own: every other test either checks the *live* push (whose
/// message was never empty) or doesn't inspect the message field at all.
/// This drives the replay path directly: a real `Installed` `LogEntry`,
/// written the same durable way `install.rs` itself writes one, then a
/// fresh connection's own reply is checked for a real, non-empty message.
///
/// Mutation: in `card::current_publishable_state`, change the `LogEvent::
/// Installed` arm's message argument from the literal `"installed"` back to
/// `entry.detail.clone().unwrap_or_default()`. Run: `RecordEvent` never sets
/// `detail` for an `Installed` entry (`install.rs`'s own `execute_install`),
/// so this test's `assert_eq!(result.message, "installed")` fails against an
/// empty string.
#[tokio::test]
async fn a_replayed_installed_result_carries_a_real_non_empty_message() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();

    let request_id = fresh_id();
    let sha256 = hex::encode([0x11; 32]);
    store
        .append_log(tunel_updated::store::LogEntry {
            ts: 1,
            event: LogEvent::Installed,
            request_id: request_id.clone(),
            sha256,
            serial: Some(1),
            sig: None,
            detail: None, // exactly what a real `RecordEvent { event: Installed, .. }` writes
        })
        .unwrap();
    assert!(store.pending().is_none());

    let store = std::sync::Arc::new(store);
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let socket = spawn_server(
        std::sync::Arc::clone(&store),
        short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf()),
    )
    .await;

    let mut client = Client::connect(&socket).await;
    let initial = client
        .recv()
        .await
        .expect("a replay of the Installed entry");
    match initial {
        UpdaterToTun::Result(result) => {
            assert_eq!(result.request_id, request_id);
            assert_eq!(result.outcome, DeployOutcome::Installed);
            assert_eq!(
                result.message, "installed",
                "a replayed Installed result must carry a real, non-empty message"
            );
        }
        other => panic!("expected a distinguishable Result, got {other:?}"),
    }
}

/// Property: a replayed `RolledBack` or `RollbackFailed` whose log line has no
/// stored detail carries an empty message, so the phone draws no cause line at
/// all. The main sentence already says what happened, and a placeholder here
/// would be shown as a lowercase fragment beneath it.
///
/// Mutation: put a fallback string back for either arm in
/// `current_publishable_state`. Run: the message is no longer empty.
#[test]
fn a_replayed_rollback_with_no_stored_detail_carries_no_cause_line() {
    for (event, outcome) in [
        (LogEvent::RolledBack, DeployOutcome::RolledBack),
        (LogEvent::RollbackFailed, DeployOutcome::RollbackFailed),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store
            .append_log(tunel_updated::store::LogEntry {
                ts: 1,
                event,
                request_id: fresh_id(),
                sha256: hex::encode([0x11; 32]),
                serial: Some(1),
                sig: None,
                detail: None,
            })
            .unwrap();
        match tunel_updated::card::current_publishable_state(&store, 0) {
            Some(UpdaterToTun::Result(result)) => {
                assert_eq!(result.outcome, outcome);
                assert_eq!(result.message, "");
            }
            other => panic!("expected a Result, got {other:?}"),
        }
    }
}

// ------------------------------------------------------------- watchdog

fn awaiting_state(request_id: &str, deadline_ms: u64) -> WatchdogState {
    WatchdogState {
        request_id: request_id.to_string(),
        serial: 7,
        sha256: hex::encode([0x22; 32]),
        candidate_build: Some("tunel-shell-abcdefabcdef".to_string()),
        phase: WatchdogPhase::Awaiting,
        deadline_ms: Some(deadline_ms),
    }
}

/// Property: while an install awaits a commit, a fresh connection — a
/// `tunneld` redialling after the install's own restart replaced it — is
/// sent `awaiting_commit` first, carrying the candidate build. While the
/// install is still `installing`, nothing is sent (not the log's trailing
/// `Installing` line, which would read as a broken install).
///
/// Mutation: in `current_publishable_state`, drop the
/// `WatchdogPhase::Awaiting` arm's result (return `None`). Run: the first
/// `recv` times out and the `expect` panics.
#[tokio::test]
async fn a_redialling_tunneld_is_sent_awaiting_commit_while_one_is_pending() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let request_id = fresh_id();
    store
        .write_watchdog_state(&awaiting_state(&request_id, far_future()))
        .unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let socket = spawn_server(
        std::sync::Arc::clone(&store),
        short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf()),
    )
    .await;

    let mut client = Client::connect(&socket).await;
    match client.recv().await.expect("awaiting_commit first") {
        UpdaterToTun::Result(result) => {
            assert_eq!(result.outcome, DeployOutcome::AwaitingCommit);
            assert_eq!(result.request_id, request_id);
            assert_eq!(
                result.candidate_build.as_deref(),
                Some("tunel-shell-abcdefabcdef")
            );
        }
        other => panic!("expected awaiting_commit, got {other:?}"),
    }

    let mut installing = awaiting_state(&request_id, far_future());
    installing.phase = WatchdogPhase::Installing;
    installing.deadline_ms = None;
    store.write_watchdog_state(&installing).unwrap();
    store
        .append_log(tunel_updated::store::LogEntry {
            ts: 1,
            event: LogEvent::Installing,
            request_id: request_id.clone(),
            sha256: installing.sha256.clone(),
            serial: Some(7),
            sig: None,
            detail: None,
        })
        .unwrap();
    let mut during = Client::connect(&socket).await;
    assert!(
        during
            .recv_timeout(Duration::from_millis(300))
            .await
            .is_none(),
        "nothing is published while the install is still running"
    );
}

/// Property: a card carries `watchdog: true`, and carries the failed
/// rollback flag exactly while `rollback-failed.json` exists.
///
/// Mutation: in `card_from_meta`, set `watchdog: false`. Run: the first
/// assertion fails. Second mutation: pass `false` for
/// `previous_rollback_failed`. Run: the flagged card's assertion fails.
#[tokio::test]
async fn the_card_carries_watchdog_and_the_failed_rollback_flag() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    stage_meta(
        &store_owned,
        &fresh_id(),
        &hex::encode([0xab; 32]),
        far_future(),
    );
    let store = std::sync::Arc::new(store_owned);
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let socket = spawn_server(
        std::sync::Arc::clone(&store),
        short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf()),
    )
    .await;

    let mut client = Client::connect(&socket).await;
    match client.recv().await.expect("the card") {
        UpdaterToTun::Card(card) => {
            assert!(card.watchdog, "this updater guards every install");
            assert!(!card.previous_rollback_failed);
        }
        other => panic!("expected a card, got {other:?}"),
    }

    store
        .write_rollback_failed_flag(&RollbackFailedFlag {
            request_id: "earlier".to_string(),
            serial: 1,
            detail: None,
        })
        .unwrap();
    let mut flagged = Client::connect(&socket).await;
    match flagged.recv().await.expect("the card") {
        UpdaterToTun::Card(card) => {
            assert!(card.watchdog);
            assert!(card.previous_rollback_failed);
        }
        other => panic!("expected a card, got {other:?}"),
    }
}

/// Property: the whole path over `card.sock` — approve, install, then a
/// device's `deploy_commit` for the same request — ends in `installed` on
/// the connection, `Installed` in the log, and no state file.
///
/// Mutation: in `card::handle_frame`, make the `Commit` arm do nothing.
/// Run: no `installed` result arrives and the `expect` panics.
#[tokio::test]
async fn a_commit_over_card_sock_confirms_the_install() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store_owned, &hex::encode(key.verifying_key().as_bytes()));
    let meta = stage_real_bundle(&store_owned, "commit");
    let store = std::sync::Arc::new(store_owned);
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let mut config = short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf());
    config.poll_interval = Duration::from_secs(60);
    let socket = spawn_server(std::sync::Arc::clone(&store), config).await;

    let mut client = Client::connect(&socket).await;
    let _card = client.recv().await;
    let serial = store.peek_next_serial().unwrap();
    client
        .send(&TunToUpdater::Response {
            device_id: "phone-1".to_string(),
            payload: signed_payload(&meta, serial, &key),
        })
        .await;
    let awaiting = client.recv().await.expect("awaiting_commit");
    assert!(matches!(
        awaiting,
        UpdaterToTun::Result(ref r) if r.outcome == DeployOutcome::AwaitingCommit
    ));

    client
        .send(&TunToUpdater::Commit {
            device_id: "ipad-2".to_string(),
            request_id: meta.request_id.clone(),
        })
        .await;
    match client.recv().await.expect("installed") {
        UpdaterToTun::Result(result) => {
            assert_eq!(result.outcome, DeployOutcome::Installed);
            assert_eq!(result.request_id, meta.request_id);
        }
        other => panic!("expected installed, got {other:?}"),
    }
    assert!(store.watchdog_state().unwrap().is_none());
    assert!(store
        .log_entries()
        .unwrap()
        .iter()
        .any(|e| e.event == LogEvent::Installed && e.request_id == meta.request_id));
}

/// Property: while `watchdog.json` exists, an approval is refused before
/// it is verified — the stage stays pending, no serial is minted, nothing
/// is logged — so the same approval can be sent again once it has settled.
///
/// Mutation: delete the `watchdog_state_exists()` check at the top of
/// `card::run_response`. Run: the approval verifies and is consumed, and
/// the "still pending" assertion fails.
#[tokio::test]
async fn an_approval_while_a_deploy_is_guarded_is_refused_without_consuming_anything() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    pin_signer(&store_owned, &hex::encode(key.verifying_key().as_bytes()));
    let meta = stage_real_bundle(&store_owned, "guarded");
    // Only possible by hand: `record_stage` refuses while the file exists.
    store_owned
        .write_watchdog_state(&awaiting_state("other", far_future()))
        .unwrap();
    let store = std::sync::Arc::new(store_owned);
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let mut config = short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf());
    config.poll_interval = Duration::from_secs(60);
    let socket = spawn_server(std::sync::Arc::clone(&store), config).await;

    let mut client = Client::connect(&socket).await;
    let _initial = client.recv().await;
    let serial = store.peek_next_serial().unwrap();
    client
        .send(&TunToUpdater::Response {
            device_id: "phone-1".to_string(),
            payload: signed_payload(&meta, serial, &key),
        })
        .await;
    match client.recv().await.expect("a refusal") {
        UpdaterToTun::Result(result) => {
            assert_eq!(result.outcome, DeployOutcome::Refused);
            assert_eq!(result.request_id, meta.request_id);
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(
        store.pending().map(|m| m.request_id),
        Some(meta.request_id.clone()),
        "the stage must still be pending"
    );
    assert_eq!(
        store.peek_next_serial().unwrap(),
        serial,
        "no serial minted"
    );
    assert!(
        store.log_entries().unwrap().is_empty(),
        "nothing logged: the approval was never verified"
    );
    assert!(!bin_dir.path().join("tunneld").exists());
}
