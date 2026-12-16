//! Integration tests for `card.sock` (`crates/tunel-updated/src/card.rs`),
//! run against `serve_card_with_config_and_gate` bound to a Unix socket and
//! backed by a [`Store`] in a temporary directory. Each test's doc comment
//! states the property it checks and a mutation that breaks it.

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
use tunel_updated::watchdog::{Restarter, SystemClock};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

// -------------------------------------------------------------- fixtures

fn card_scratch_in(parent: impl AsRef<Path>) -> tempfile::TempDir {
    let parent = parent.as_ref();
    std::fs::create_dir_all(parent).expect("create card fixture scratch parent");
    tempfile::tempdir_in(parent).expect("create card fixture scratch directory")
}

#[test]
fn card_fixture_creates_its_missing_scratch_parent() {
    let outer = card_scratch_in("../../tmp/t");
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

/// Stages bundle bytes that are not a valid tar through `Store::record_stage`,
/// for tests that need a pending stage and do not run the install path. Tests
/// of the install path use [`stage_real_bundle`].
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

/// Stages a valid tar bundle (three binaries and two PWA files) through
/// `Store::record_stage`, for tests that run the whole verify, mint, consume
/// and install sequence of `card::run_response`.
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

    async fn recv(&mut self) -> Option<UpdaterToTun> {
        self.recv_timeout(WAIT).await
    }

    /// Returns `None` if nothing arrives within `dur` or the connection
    /// closes. A `dur` other than [`WAIT`] is a window in which no frame is
    /// expected. Read and decode errors fail the test, so they cannot pass as
    /// silence.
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

    /// The server closes the connection this way after refusing a malformed line.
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

/// Spawns `serve_card_with_config_and_gate` on a Unix socket in its own
/// temporary directory and returns the socket path. The server task runs until
/// the test's runtime shuts down.
async fn spawn_server(store: std::sync::Arc<Store>, config: CardConfig) -> PathBuf {
    // `serve_card_with_config_and_gate` is the only entry point, with no
    // wrapper that creates its own gate, so that `main.rs` cannot stop
    // sharing the gate with `stage.sock`. No test using this helper also runs
    // `stage.sock`, so it passes a fresh, unshared gate.
    spawn_server_with_gate(
        store,
        config,
        std::sync::Arc::new(std::sync::Mutex::new(())),
    )
    .await
}

/// Like [`spawn_server`], with a caller-supplied cross-socket gate, for tests
/// in which `card.sock` and `stage.sock` share one gate as `main.rs` wires them
/// (`serve_card_with_config_and_gate` and
/// `stage::serve_stage_with_config_and_gate`).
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
    let dir = card_scratch_in("../../tmp/t").keep();
    // Integration tests run in the crate directory. The relative path keeps
    // the socket path within the `sun_path` length limit in deep worktrees.
    let path = Path::new("../../tmp/t")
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

/// Spawns a `stage.sock` server that shares `cross_socket_gate` with a
/// `card.sock` server from [`spawn_server_with_gate`], as `main.rs` wires the
/// two servers.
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

/// A root slot whose unit never reads as active, so no deploy in these tests
/// is refused for a running root command. Root requests are tested in
/// `tests/root.rs`.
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

/// Replaces `systemctl`. It records each restart's label in order, fails each
/// label named in `fail` once, and restarts no unit.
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

// ------------------------------------------- enrolment and first state

/// Property: a `TunToUpdater::Enroll` produces exactly one
/// `UpdaterToTun::Fingerprint`, addressed to the enrolling `device_id` and
/// echoing its `nonce`, and no `Card`.
///
/// Mutation: in `card::handle_enroll`, after sending the `Fingerprint`, also
/// send `current_publishable_state(&store)` when it is `Some`, as if enrolling
/// re-sent the state. Run: with a stage pending, the final
/// `recv_timeout(..).is_none()` assertion fails because a `Card` arrives.
#[tokio::test]
async fn enroll_produces_exactly_one_fingerprint_and_no_card() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    // With a stage pending, a wrongly sent extra frame is a `Card`, which the
    // final assertion detects.
    stage_meta(&store, &fresh_id(), &hex::encode([0xab; 32]), far_future());

    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let socket = spawn_server(
        store,
        short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf()),
    )
    .await;

    let mut client = Client::connect(&socket).await;
    // Every connection first receives the current state `Card` (see the
    // fresh-connection test below). Reading it before enrolling keeps it from
    // being counted as a reply to `Enroll`.
    let initial = client.recv().await;
    assert!(matches!(initial, Some(UpdaterToTun::Card(_))));

    client
        .send(&TunToUpdater::Enroll {
            device_id: "phone-1".to_string(),
            deploy_pub: hex::encode(
                proto::identity::new_signing_key()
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

    // No further frame, in particular no `Card`, arrives within a window six
    // times the poll interval.
    let extra = client.recv_timeout(Duration::from_millis(300)).await;
    assert!(extra.is_none(), "expected no further frame, got {extra:?}");
}

/// Property: a fresh connection receives the pending `DeployCard` first,
/// before it sends anything. `tunneld` reconnects after its own restart (the
/// last step of an install) with no state of its own, so without this frame
/// the phone would stop showing a stage that is still pending. The test models
/// an updater restart: it stages through one `Store`, drops it (releasing the
/// store's exclusive lock as a process exit does), opens a second `Store` on
/// the same directory, and only then serves and connects.
///
/// Mutation (performed and reverted): in `card::handle_connection`, delete
/// the block that sends `initial` before starting the poller and the read
/// loop. Run: the initial receive times out (`recv_timeout` returns `None`)
/// instead of yielding the expected `Card`.
/// Reverted after confirming the failure.
#[tokio::test]
async fn a_fresh_connection_with_a_stage_pending_is_sent_the_card_first_surviving_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let request_id = fresh_id();
    let sha256 = hex::encode([0xcd; 32]);
    {
        let store = Store::open(dir.path()).unwrap();
        stage_meta(&store, &request_id, &sha256, far_future());
        // Dropping `store` releases the whole-directory lock, as a process
        // exit does.
    }

    // A restarted process opens the store again and has only what is on
    // disk about the pending stage.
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

/// Property: a process connected to `card.sock` cannot cause an install
/// without a validly signed `Response`, because `verify_deploy` checks the
/// signature, not the socket permission. The connection here stands in for a
/// misconfigured socket permission, which a test cannot reproduce because it
/// cannot create the real `tunneld` system group. A forged payload is refused,
/// the pending stage stays, and nothing is installed.
///
/// Mutation: in `card::run_response`, delete the
/// `match verify::verify_deploy(..)` guard and install unconditionally. Run: the
/// assertion that `store.pending()` is still `Some` fails, because the
/// unverified bundle is consumed.
///
/// The refusal also carries the outstanding failed-rollback flag. Mutation:
/// in `card::refusal_shell`, set `outstanding_rollback_failure: false`. Run: the
/// flag assertion fails.
#[tokio::test]
async fn a_forged_response_cannot_install_without_a_valid_signature() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    let meta = stage_real_bundle(&store_owned, "forged");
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

    // No signer is pinned, so a signature from any key fails verification.
    let forged_key = proto::identity::new_signing_key();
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
            // Mutation: leave `reason` unset in `card::refusal_result`. Run:
            // this assertion fails.
            assert_eq!(
                result.reason.as_deref(),
                Some(proto::update::deploy_reason::KEY_NOT_TRUSTED)
            );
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

/// Property: a line that does not parse as JSON ends the connection, without
/// being skipped and without stopping the server, which keeps serving other
/// connections.
///
/// Mutation: in `card::read_loop`, change the `Err(err) => { ...; return; }`
/// arm of the `serde_json::from_str` match to `Err(_) => continue`. Run:
/// `Client::closed` returns `false`, because the connection stays open.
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

    let mut second = Client::connect(&socket).await;
    second
        .send(&TunToUpdater::Enroll {
            device_id: "phone-2".to_string(),
            deploy_pub: hex::encode(
                proto::identity::new_signing_key()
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
/// the connection instead of being buffered without bound.
///
/// Mutation: in `card::read_loop`, change `.take(shared.config.max_line_bytes
/// + 1)` to `.take(u64::MAX)`. Run: the server then waits for a newline that never
/// arrives, and `Client::closed` times out and returns `false`.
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

/// Property: a `Response` arriving sooner than `response_min_interval` after
/// the previous one is dropped before `verify_deploy` and its `log.jsonl`
/// write (`card.rs` module doc, "Bounding the log writes a connection can
/// cause before a signature is checked"). With monotonic time held fixed
/// across two `Response` frames, one `Refused` entry is logged. The reply to
/// a following `Enroll` shows the second `Response` was read. Advancing time
/// by the interval admits a third `Response` and a second log entry.
///
/// Mutation: bypass `admit_response` in `card::handle_response`. The second
/// response reaches `verify_deploy`, so a refusal arrives before the
/// enrollment fingerprint and a second `Refused` entry is logged.
#[tokio::test]
async fn a_response_faster_than_the_minimum_interval_is_refused_before_touching_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let deploy_pub = hex::encode(
        proto::identity::new_signing_key()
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
    // Re-enrolling an existing candidate writes nothing to disk. Its reply
    // is the next frame after any reply to the second response, so the test
    // needs no silence window.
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

// Approval records that the producer owns this gate. Joining it afterwards
// waits for durable file work before starting the bounded socket receive.
async fn join_approved_install(
    store: &std::sync::Arc<Store>,
    gate: &std::sync::Arc<Mutex<()>>,
    request_id: &str,
) {
    let store = store.clone();
    let gate = gate.clone();
    let request_id = request_id.to_owned();
    tokio::task::spawn_blocking(move || {
        wait("this request's install producer to record Approved", || {
            let entries = store.log_entries().map_err(|e| e.to_string())?;
            if entries
                .iter()
                .any(|e| e.request_id == request_id && e.event == LogEvent::Approved)
            {
                return Ok(Some(()));
            }
            if !entries.is_empty() {
                return Err(format!("unexpected log before approval: {entries:?}"));
            }
            Ok(None)
        });
        drop(gate.lock().unwrap());
    })
    .await
    .unwrap();
}

/// Property: a valid approval installs under the watchdog. The live build is
/// copied aside, `tunel-cp` and then `tunneld` restart, and only after both
/// does the connection receive `awaiting_commit` carrying the bundle's build
/// id. The log has no `Installed` entry until a device commits.
///
/// Mutation: in `Watchdog::install_holding_gate`, append `Installed` just
/// before the phase moves to `awaiting`. Run: the "no Installed yet"
/// assertion fails.
#[tokio::test]
async fn a_valid_response_installs_restarts_in_order_then_publishes_awaiting_commit() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    let key = proto::identity::new_signing_key();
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
    // The poller also publishes `awaiting_commit` from the state file. A long
    // poll interval ensures the frame received came from the install path.
    config.poll_interval = Duration::from_secs(60);
    let install_gate = std::sync::Arc::new(Mutex::new(()));
    let socket =
        spawn_server_with_gate(std::sync::Arc::clone(&store), config, install_gate.clone()).await;

    let mut client = Client::connect(&socket).await;
    let _initial = client.recv().await; // the Card

    let serial = store.peek_next_serial().unwrap();
    client
        .send(&TunToUpdater::Response {
            device_id: "phone-1".to_string(),
            payload: signed_payload(&meta, serial, &key),
        })
        .await;

    join_approved_install(&store, &install_gate, &meta.request_id).await;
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

/// The server started with a caller-supplied gate, as `main.rs` starts it to
/// share the gate with `stage.sock`, answers `Enroll` with a `Fingerprint`.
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
                proto::identity::new_signing_key()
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

/// Property: `card::Shared::install_gate` is the `Arc` passed to
/// `serve_card_with_config_and_gate`, so a signed `Response` waits while
/// another holder has the shared gate. The `stage.sock` side is tested by
/// `cancel_is_blocked_by_the_cross_socket_gate_for_the_whole_install`, which
/// does not detect a card server that builds its own gate. Without this test a
/// mutation doing that passed the whole suite, because no test drove a
/// `Response` through that entry point far enough to take the gate.
///
/// A `spawn_blocking` closure holds `cross_socket_gate` directly, so the test
/// does not depend on how long a real install takes. The test asserts that no
/// reply arrives while the gate is held and that one arrives once it is
/// released.
///
/// Mutation (performed and reverted): in `card::serve_card_with_config_and_gate`,
/// replace the `install_gate: cross_socket_gate` field with
/// `install_gate: Arc::new(std::sync::Mutex::new(()))`. Run: the `Response` is
/// processed immediately while the external holder has `cross_socket_gate`,
/// a reply arrives well inside the no-reply window, and the first assertion fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn card_response_is_blocked_by_the_cross_socket_gate_until_released() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    let key = proto::identity::new_signing_key();
    pin_signer(&store_owned, &hex::encode(key.verifying_key().as_bytes()));
    let meta = stage_real_bundle(&store_owned, "card-gate-block");
    let store = std::sync::Arc::new(store_owned);
    let cross_socket_gate = std::sync::Arc::new(std::sync::Mutex::new(()));

    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let mut config = short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf());
    config.poll_interval = Duration::from_secs(60); // no poller frame during the test
    let socket = spawn_server_with_gate(
        std::sync::Arc::clone(&store),
        config,
        std::sync::Arc::clone(&cross_socket_gate),
    )
    .await;

    // Holds the gate as `stage.sock`'s `handle_cancel` or another running
    // `run_response` would.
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

    // `run_response` cannot start while the gate is held, so no reply arrives.
    let reply = client.recv_timeout(Duration::from_millis(300)).await;
    assert!(
        reply.is_none(),
        "run_response must not have started while an external holder owned the shared gate, \
         got {reply:?}"
    );

    release_tx.send(()).unwrap();
    holder.await.unwrap();

    join_approved_install(&store, &cross_socket_gate, &meta.request_id).await;
    let reply = client
        .recv()
        .await
        .expect("a reply once the gate is released");
    assert!(
        matches!(reply, UpdaterToTun::Result(_)),
        "expected a Result once the gate was released, got {reply:?}"
    );
}

/// Property: `stage.sock`'s `Shared::cross_socket_gate` is the lock
/// `card.sock` holds as `Shared::install_gate`, so a `cancel` waits for the
/// whole install. A `spawn_blocking` closure holds `cross_socket_gate` as
/// `run_response` holds it for its verify, mint, consume and install sequence.
/// A `cancel` naming the pending stage is sent on `stage.sock`. The test
/// asserts the cancel has not completed while the gate is held and completes
/// once it is released.
///
/// A test that made 15 attempts to land a `cancel` inside the window
/// `Store::consume_pending`'s doc comment names (between moving the bundle
/// and removing its `.meta`) rarely hit it, so it passed under many broken
/// implementations. A test that raced a real `Response`, installing
/// through a fake `systemctl` script, against a `cancel` and compared their
/// completion times was flaky for a reason unrelated to the gate: executing
/// the just-written script from a `spawn_blocking` thread intermittently
/// failed with "No such file" from the shell's shebang re-exec, after the
/// file was on disk. The same write, chmod and exec sequence run 50 times in
/// a bash loop without Tokio never failed, so the failure is specific to this
/// crate's multi-threaded test harness. Holding the gate directly needs no
/// subprocess.
///
/// Mutation (performed and reverted): start the `stage.sock` server with a
/// new, unshared gate
/// (`spawn_stage_server_with_gate(store, Arc::new(Mutex::new(())))`) instead
/// of `cross_socket_gate`. Run: the `cancel` completes almost immediately,
/// before the gate is released, and `assert!(!cancel.is_finished(), ...)` fails.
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

    // Holds the gate on a blocking-pool thread, as `run_response` holds
    // `Shared::install_gate` for its whole sequence.
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let (acquired_tx, acquired_rx) = std::sync::mpsc::channel::<()>();
    let held_gate = std::sync::Arc::clone(&cross_socket_gate);
    let holder = tokio::task::spawn_blocking(move || {
        let _guard = held_gate.lock().unwrap_or_else(|e| e.into_inner());
        acquired_tx.send(()).unwrap();
        let _ = release_rx.recv(); // blocks until the test sends the release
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

    // An unblocked cancel finishes well inside this window.
    window_async(
        Duration::from_millis(200),
        "an unblocked cancel would finish",
    )
    .await;
    assert!(
        !cancel.is_finished(),
        "the cancel completed while the cross-socket gate was still held — it must have been          blocked waiting for it"
    );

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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_queued_behind_an_install_reports_not_cleared_and_never_withdraws() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let key = proto::identity::new_signing_key();
    pin_signer(&store, &hex::encode(key.verifying_key().as_bytes()));
    let meta = stage_real_bundle(&store, "cancel-race");
    let payload = signed_payload(&meta, store.peek_next_serial().unwrap(), &key);
    let gate = std::sync::Arc::new(Mutex::new(()));
    let root = std::sync::Arc::new(idle_root_slot(&store));
    let mut notices = root.subscribe();
    let socket_dir = tempfile::tempdir().unwrap();
    let path = socket_dir.path().join("stage.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    tokio::spawn(tunel_updated::stage::serve_stage_with_config_and_gate(
        store.clone(),
        listener,
        Default::default(),
        gate.clone(),
        root,
    ));
    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    let watchdog = short_config(bin_dir.path().to_path_buf(), pwa_dir.path().to_path_buf())
        .watchdog(store.clone(), gate.clone());
    let (release, released) = std::sync::mpsc::channel();
    let (acquired, ready) = std::sync::mpsc::channel();
    let install_store = store.clone();
    let installer = tokio::task::spawn_blocking(move || {
        let _guard = gate.lock().unwrap();
        acquired.send(()).unwrap();
        released.recv_timeout(WAIT).unwrap();
        let verified = tunel_updated::verify::verify_deploy(&install_store, &payload).unwrap();
        let serial = install_store.next_serial().unwrap();
        let (_, retained) = install_store.consume_pending(serial).unwrap();
        let mut outcomes = Vec::new();
        watchdog.install_holding_gate(&verified, retained, &mut |r| outcomes.push(r));
        assert_eq!(
            outcomes.last().unwrap().outcome,
            DeployOutcome::AwaitingCommit
        );
    });
    ready.recv_timeout(WAIT).unwrap();
    let id = meta.request_id.clone();
    let cancel = tokio::spawn(async move {
        let stream = UnixStream::connect(path).await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut line = serde_json::to_vec(&json!({ "verb": "cancel", "request_id": id })).unwrap();
        line.push(b'\n');
        write.write_all(&line).await.unwrap();
        let mut answer = String::new();
        BufReader::new(read).read_line(&mut answer).await.unwrap();
        serde_json::from_str::<serde_json::Value>(&answer).unwrap()
    });
    window_async(
        Duration::from_millis(200),
        "cancel cannot finish with the install gate held",
    )
    .await;
    assert!(!cancel.is_finished());
    release.send(()).unwrap();
    installer.await.unwrap();
    let answer = tokio::time::timeout(WAIT, cancel).await.unwrap().unwrap();
    assert_eq!(answer, json!({ "ok": true, "cleared": false }));
    assert!(matches!(
        notices.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    assert!(store.pending().is_none());
    assert_eq!(
        std::fs::read(bin_dir.path().join("tunneld")).unwrap(),
        b"tunneld-cancel-race"
    );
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

/// Property: once `run_response`'s `spawn_blocking` closure has started,
/// dropping the Tokio runtime, as `main.rs` does at shutdown (its module doc,
/// "Shutdown"), blocks until the closure finishes instead of stopping it
/// partway.
///
/// The guarantee does not cover a signal arriving at any point of a
/// `Response`. A standalone probe outside this crate showed that a spawned
/// async task that has not yet reached its `spawn_blocking` call when the
/// runtime is dropped is cancelled and never makes that call, while a
/// `spawn_blocking` closure already running on a blocking-pool thread is
/// waited for. This test covers only the second case: it polls
/// `store.log_entries()` until the `Approved` entry appears, which
/// `verify_deploy` writes from inside the closure, and only then drops the
/// runtime. It says nothing about the window before the closure starts, and
/// `main.rs`'s "Shutdown" section states the same limit.
///
/// Mutation: no single line in this crate flips this test, because it checks
/// a Tokio guarantee the crate depends on. The standalone probe checked that
/// guarantee directly: dropping a multi-thread `Runtime` while a
/// `spawn_blocking` closure was running let it finish and write a marker
/// file, and dropping it while an async task had not yet reached its
/// `spawn_blocking` call left no marker file. That difference is why the test
/// waits for `Approved` before dropping the runtime.
#[test]
fn dropping_the_runtime_after_the_blocking_install_has_started_lets_it_finish() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    let key = proto::identity::new_signing_key();
    pin_signer(&store_owned, &hex::encode(key.verifying_key().as_bytes()));
    let meta = stage_real_bundle(&store_owned, "shutdown");
    let store = std::sync::Arc::new(store_owned);
    let serial = store.peek_next_serial().unwrap();
    let payload = signed_payload(&meta, serial, &key);

    let bin_dir = tempfile::tempdir().unwrap();
    let pwa_dir = tempfile::tempdir().unwrap();
    // `Approved` is written early in the blocking closure, before either
    // restart. The slow `tunneld` restart keeps the closure running when the
    // test drops the runtime.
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
            // No reply is awaited: the runtime must be dropped before the
            // install finishes.
        });

        // Synchronous `Store` reads, which need no runtime, show when the
        // blocking closure has started. The test's doc comment says why the
        // drop must come after that point.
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
        // until every running `spawn_blocking` closure finishes. The
        // `Approved` entry shows the install closure is running.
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

// ----------------------------------- failed restarts and replayed results

/// Property: a `tunneld` restart that fails or overruns its limit (the fake
/// returns the overrun error text) after every file step succeeded leads
/// directly to a rollback. The copy is put back, both daemons are restarted
/// again in order, the connection receives `rolled_back` with reason
/// `restart_failed`, the log records `RolledBack`, and a new connection
/// receives the same result on replay.
///
/// Mutation: in `Watchdog::install_holding_gate`, ignore a restart's result.
/// Run: the reply is `awaiting_commit`, not `rolled_back`, and the outcome
/// assertion fails.
#[tokio::test]
async fn a_restart_that_fails_or_overruns_leads_straight_to_a_rollback() {
    let dir = card_scratch_in("../../tmp/t");
    let store_owned = Store::open(dir.path()).unwrap();
    let key = proto::identity::new_signing_key();
    pin_signer(&store_owned, &hex::encode(key.verifying_key().as_bytes()));
    let meta = stage_real_bundle(&store_owned, "restart-fails");
    let store = std::sync::Arc::new(store_owned);

    let bin_dir = card_scratch_in("../../tmp/t");
    let pwa_dir = card_scratch_in("../../tmp/t");
    std::fs::write(bin_dir.path().join("tunneld"), b"tunneld-live").unwrap();
    let restarter = std::sync::Arc::new(FakeRestarter::failing(&["tunneld"]));
    let mut config = config_with(
        bin_dir.path().to_path_buf(),
        pwa_dir.path().to_path_buf(),
        std::sync::Arc::clone(&restarter),
    );
    config.poll_interval = Duration::from_secs(60);
    let install_gate = std::sync::Arc::new(Mutex::new(()));
    let (socket, listener) = spawn_server_with_gate_and_handle(
        std::sync::Arc::clone(&store),
        config,
        install_gate.clone(),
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

    join_approved_install(&store, &install_gate, &meta.request_id).await;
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
            // These reads take no install gate and do not wait for a
            // producer, so they record the state when the `Result` was
            // missing, not a later one.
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
            assert_eq!(
                result.reason.as_deref(),
                Some(proto::update::deploy_reason::RESTART_FAILED)
            );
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
            assert_eq!(
                result.reason.as_deref(),
                Some(proto::update::deploy_reason::RESTART_FAILED)
            );
        }
        other => panic!("expected the rollback on replay, got {other:?}"),
    }
}

/// Property: after a crash between a successful `consume_pending` and the end
/// of the install (`log.jsonl` holds `Approved` and `Installing` with no
/// later entry for that serial, and there is no `watchdog.json`), a new
/// connection receives a `Refused` result for that request instead of no
/// frame. The binaries may be partly installed, and `LogEvent::Installing`
/// exists to make that state visible.
///
/// Mutation (performed and reverted): in `current_publishable_state`, make
/// the `LogEvent::Installing` arm return `None`. Run: the first receive times
/// out (`None`) instead of yielding a `Result`, and the `expect(..)` panics.
#[tokio::test]
async fn a_trailing_installing_with_no_completion_replays_as_a_distinguishable_result() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();

    // Writes the log a crash leaves: `Approved` followed by `Installing`
    // with nothing after it for the same serial. `Store::append_log` is the
    // write path `verify_deploy` and `install.rs` use. The test calls it
    // directly instead of killing a real install partway, which the
    // `install` module's own tests cover.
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
    // `consume_pending` already ran, so no stage is pending.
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

/// Property: the minimum interval between `Response` frames applies to the
/// whole process, not to each connection, so reconnecting does not reset it.
/// With monotonic time held fixed, a `Response` on a second connection
/// produces no reply and no new `log.jsonl` entry, as on one connection. The
/// reply to a following `Enroll` shows the second `Response` was read.
/// Advancing time by the interval admits a third `Response` and a second log
/// entry.
///
/// Mutation: reset `Shared::last_response_at` when a connection starts.
/// The second connection's response is admitted, so a refusal arrives
/// before the enrollment fingerprint and the log gains a second entry.
#[tokio::test]
async fn the_rate_limit_survives_a_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    let deploy_pub = hex::encode(
        proto::identity::new_signing_key()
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
    drop(first_client);

    // A new connection at the same injected monotonic instant.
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
    // Re-enrolling an existing candidate writes nothing to disk. The
    // fingerprint reply shows the `Response` sent before it was read.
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

/// Property: a replayed `Installed` result whose log line has no `detail`
/// carries the message `"installed"`, as the live result does. Other tests
/// check the live result or do not read the message, so only this test
/// covers the replay path's message.
///
/// Mutation: in `card::current_publishable_state`, change the
/// `LogEvent::Installed` arm's message from `"installed"` to
/// `entry.detail.clone().unwrap_or_default()`. Run: `RecordEvent` never sets
/// `detail` for an `Installed` entry (`install.rs`'s own `execute_install`),
/// so the message is empty and the `"installed"` assertion fails.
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
            detail: None,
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
/// Mutation: give either arm in `current_publishable_state` a fallback string
/// for a missing detail. Run: the message is no longer empty.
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

/// Property: while an install awaits a commit, a new connection receives
/// `awaiting_commit` with the candidate build first. Such a connection is the
/// `tunneld` that the install restarted, connecting again. While the
/// watchdog phase is still `installing`, nothing is sent. Replaying the log's
/// trailing `Installing` line then would show the install as broken.
///
/// Mutation: in `current_publishable_state`, make the
/// `WatchdogPhase::Awaiting` arm return `None`. Run: the first `recv` times out
/// and the `expect` panics.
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
/// Mutation: in `card_from_meta`, set `watchdog: false`. Run: the first assertion
/// fails. Second mutation: pass `false` for `previous_rollback_failed`. Run: the
/// flagged card's assertion fails.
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

/// Property: an approval, its install, and then a device's `deploy_commit`
/// for the same request over `card.sock` end with `installed` on the
/// connection, `Installed` in the log, and no `watchdog.json`.
///
/// Mutation: in `card::handle_frame`, make the `Commit` arm do nothing. Run: no
/// `installed` result arrives and the `expect` panics.
#[tokio::test]
async fn a_commit_over_card_sock_confirms_the_install() {
    let dir = card_scratch_in("../../tmp/t");
    let store_owned = Store::open(dir.path()).unwrap();
    let key = proto::identity::new_signing_key();
    pin_signer(&store_owned, &hex::encode(key.verifying_key().as_bytes()));
    let meta = stage_real_bundle(&store_owned, "commit");
    let store = std::sync::Arc::new(store_owned);
    let bin_dir = card_scratch_in("../../tmp/t");
    let pwa_dir = card_scratch_in("../../tmp/t");
    let bin_path = bin_dir.path().to_path_buf();
    let pwa_path = pwa_dir.path().to_path_buf();
    let restarter = std::sync::Arc::new(FakeRestarter::default());
    let mut config = config_with(bin_path.clone(), pwa_path.clone(), restarter.clone());
    config.poll_interval = Duration::from_secs(60);
    let install_gate = std::sync::Arc::new(Mutex::new(()));
    let socket = spawn_server_with_gate(store.clone(), config, install_gate.clone()).await;

    let mut client = Client::connect(&socket).await;
    let initial = client.receive(WAIT).await;
    if !matches!(&initial, Ok(ReceiveOutcome::Frame(UpdaterToTun::Card(card)))
        if card.request_id == meta.request_id)
    {
        let store_path = dir.keep();
        let bin_path = bin_dir.keep();
        let pwa_path = pwa_dir.keep();
        panic!("initial card={initial:?}; request={}; store={store_path:?}; bin={bin_path:?}; pwa={pwa_path:?}", meta.request_id);
    }
    let serial = store.peek_next_serial().unwrap();
    client
        .send(&TunToUpdater::Response {
            device_id: "phone-1".to_string(),
            payload: signed_payload(&meta, serial, &key),
        })
        .await;
    // The real durable install is a prerequisite to testing the commit;
    // the socket deadline bounds publication after that producer finishes.
    join_approved_install(&store, &install_gate, &meta.request_id).await;
    let received = client.receive(WAIT).await;
    if !matches!(&received, Ok(ReceiveOutcome::Frame(UpdaterToTun::Result(result)))
        if result.outcome == DeployOutcome::AwaitingCommit && result.request_id == meta.request_id)
    {
        let watchdog = store.watchdog_state();
        let log = store.log_entries();
        let rollback = store.rollback_failed_flag();
        let calls = match restarter.calls.try_lock() {
            Ok(calls) => format!("{calls:?}"),
            Err(error) => format!("unavailable: {error}"),
        };
        let store_path = dir.keep();
        let bin_path = bin_dir.keep();
        let pwa_path = pwa_dir.keep();
        panic!("expected this request's awaiting result; request={}; receive={received:?}; watchdog={watchdog:?}; log={log:?}; rollback={rollback:?}; calls={calls}; preserved store={store_path:?}; bin={bin_path:?}; pwa={pwa_path:?}", meta.request_id);
    }
    let awaiting = match received {
        Ok(ReceiveOutcome::Frame(frame)) => frame,
        _ => unreachable!("checked above"),
    };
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
/// verification. The stage stays pending, no serial is minted and nothing is
/// logged, so the same approval can be sent again after the guarded deploy
/// is committed or rolled back.
///
/// Mutation: delete the `watchdog_state_exists()` check at the top of
/// `card::run_response`. Run: the approval verifies and is consumed, and the
/// "still pending" assertion fails.
#[tokio::test]
async fn an_approval_while_a_deploy_is_guarded_is_refused_without_consuming_anything() {
    let dir = tempfile::tempdir().unwrap();
    let store_owned = Store::open(dir.path()).unwrap();
    let key = proto::identity::new_signing_key();
    pin_signer(&store_owned, &hex::encode(key.verifying_key().as_bytes()));
    let meta = stage_real_bundle(&store_owned, "guarded");
    // Written after staging, because `record_stage` refuses while
    // `watchdog.json` exists.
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
            assert_eq!(
                result.reason.as_deref(),
                Some(proto::update::deploy_reason::PREVIOUS_PENDING)
            );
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
