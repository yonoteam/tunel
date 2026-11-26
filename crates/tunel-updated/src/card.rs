//! `card.sock`: the socket `tunneld` connects to.
//!
//! `stage.sock` (`crate::stage`) takes one connection per request, short
//! except for `root`, which stays open until the phone answers.
//! `card.sock` is a single long-lived duplex connection: `tunneld` connects
//! once at startup, receives this daemon's cards and results, and forwards
//! the device frames `deploy_response`, `deploy_enroll` and `deploy_commit`
//! back over it. Both directions carry newline-delimited JSON, one
//! [`UpdaterToTun`] or [`TunToUpdater`] value per line, in the shape of
//! `#[serde(tag = "op", ...)]`.
//!
//! ## Why this socket does not authenticate its caller
//!
//! This module checks no `SO_PEERCRED`. The channel is authenticated by the
//! socket's file mode alone: `main.rs` binds it `0660 root:tunneld`, so the
//! `tunneld` service user can connect and no process running as the operator
//! (residents included) can. `stage.sock` differs: any process with the
//! operator's UID can reach it, so it treats every byte as
//! attacker-influenced. Connection identity still authorizes no install. A
//! `Response` frame is acted on only if [`crate::verify::verify_deploy`]
//! accepts its inner signature against a pinned key, whichever process sent
//! the bytes. A connection that reached this socket through a misconfigured
//! permission therefore needs a signature that only an enrolled, promoted
//! phone key can produce. `tests/card.rs`'s adversarial test drives that case
//! directly, because a test process cannot create the `tunneld` system group.
//!
//! ## Each new connection receives the current state first
//!
//! An install restarts `tunneld` last, so the `card.sock` connection that
//! carried the approval is closed by the install itself. The restarted
//! `tunneld` reconnects with an empty ring, so what it replays must come from
//! durable state, not from an in-memory subscription. [`handle_connection`]
//! therefore sends [`current_publishable_state`] before reading anything from
//! the peer: the pending [`DeployCard`] if a stage is quarantined, otherwise
//! the most recent completed [`DeployResult`] in this store's log (that
//! function's doc comment says which entries count and why a bare `Refused`
//! entry is excluded). Each connection is also polled every
//! `Shared::config.poll_interval`, so a new stage on `stage.sock` or a
//! finished install reaches an already-connected `tunneld` without a
//! reconnect.
//!
//! ## The install runs under the watchdog
//!
//! [`run_response`] verifies, mints a serial and consumes the stage, then
//! passes the install to `crate::watchdog`. The watchdog copies the live
//! build aside, writes `watchdog.json`, installs, restarts `tunel-cp` and then
//! `tunneld` (each under its own time limit), and only then publishes
//! `awaiting_commit`. The `tunneld` restart closes the connection the
//! approval arrived on, so a device normally receives `awaiting_commit`
//! through the next connection's replay ([`current_publishable_state`]). A
//! device's `deploy_commit` arrives as [`TunToUpdater::Commit`] and
//! `crate::watchdog::Watchdog::commit` settles it under the same install
//! gate. While `watchdog.json` exists, an approval is refused before anything
//! is verified, minted or consumed.
//!
//! ## Bounding the log writes a connection can cause before a signature is checked
//!
//! `crate::verify::verify_deploy` appends a `Refused` line to `log.jsonl` for
//! every malformed or forged `deploy_response`, so a probe against the
//! approval channel leaves a durable record. `store.rs` neither rate-limits
//! nor evicts `log.jsonl`, because it is an append-only audit trail. Without a
//! bound here, a peer sending malformed `Response` frames continuously would
//! grow that file without limit at no cost to itself. Two limits apply in
//! this module. [`read_loop`] closes the connection on the first frame that
//! fails to parse. A **process-wide minimum interval between `Response`
//! frames** ([`CardConfig::response_min_interval`], tracked in
//! [`Shared::last_response_at`]) refuses a faster `Response` without calling
//! `verify_deploy`, so without appending anything. The interval is
//! process-wide because reconnecting must not reset it. A per-connection
//! limit was measured: 25 cycles of connect, one `Response`, disconnect wrote
//! 25 log lines in under a second at the production interval of 200ms. These
//! limits bound the rate this module adds to `log.jsonl`. They do not rotate
//! or cap the file.
//!
//! ## The race between `consume_pending` and `stage.sock`'s `cancel`
//!
//! `crate::stage`'s own `Shared::gate` serializes `stage.sock` callers with
//! each other only. Suppose `handle_cancel` or the expiry sweep removes a
//! stage's `.meta` after `consume_pending` has moved the bundle into
//! `installed/` but before `consume_pending` removes the `.meta` itself. Then
//! `consume_pending` returns `Err`, the phone is told "an internal error",
//! the serial minted for the approval is spent, and
//! `installed/<serial>.bundle` stays on disk with no `Installed` entry and
//! nothing that ever removes it.
//!
//! [`Shared::install_gate`] closes that window. It is the same
//! `Arc<std::sync::Mutex<()>>` as `crate::stage::Shared::cross_socket_gate`,
//! constructed once by `main.rs` and passed to both servers through
//! [`serve_card_with_config_and_gate`] and
//! `crate::stage::serve_stage_with_config_and_gate`. [`run_response`] holds it
//! for the whole verify, mint, consume and install sequence. That also
//! serializes two concurrent `Response` frames, which closes the gap between a
//! peeked and a minted serial that `crate::verify::VerifiedDeploy::serial`
//! describes ([`run_response`] re-checks it). `stage.rs`'s `handle_cancel`
//! and expiry sweep hold the same lock around their `clear_pending` call
//! only, so a `cancel` or a sweep tick during an install waits until the
//! install's sequence has finished. `tests/card.rs`'s
//! `cancel_is_blocked_by_the_cross_socket_gate_for_the_whole_install` tests
//! this deterministically: a `cancel` issued during an install completes only
//! after the install's `Result` has been delivered.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;

use proto::update::{DeployCard, DeployOutcome, DeployResult, TunToUpdater, UpdaterToTun};

use crate::ceremony;
use crate::install::Operator;
use crate::root::{RootSlot, ROOT_COMMAND_RUNNING};
use crate::store::{LogEntry, LogEvent, StagedMeta, Store, WatchdogPhase};
use crate::verify::{self, VerifyError};
use crate::watchdog::{self, Clock, CommitOutcome, Restarter, Watchdog};

/// How many leading hex characters of a bundle's SHA-256
/// [`DeployCard::short_hash`] carries. The field is for display only, and the
/// signature does not cover it (see `proto::update`'s module doc). It is
/// longer than a signer-key fingerprint's 8 characters, which the operator
/// compares by eye and must stay short. Nobody compares a bundle hash by eye.
/// It is shown so that an entry in `log.jsonl` can be matched to a card later.
const SHORT_HASH_LEN: usize = 12;

/// The longest NDJSON line [`CardConfig::new`] lets this module read before
/// it closes the connection. It fits a [`DeployCard`] with every target this
/// crate can produce (four) and long commit and summary text. It is far below
/// [`crate::bundle::MAX_BUNDLE_BYTES`], because this socket carries metadata
/// and never bundle bytes.
const MAX_LINE_BYTES: u64 = 64 * 1024;

/// [`CardConfig::new`]'s poll interval (module doc, "Each new connection
/// receives the current state first"). At one second, a stage arriving on
/// `stage.sock` while `tunneld` is connected reaches the phone without a
/// noticeable delay. Each poll reads `Store::pending` and `Store::log_entries`,
/// which are small local reads.
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// [`CardConfig::new`]'s minimum spacing between two `Response` frames that
/// this process passes to [`crate::verify::verify_deploy`] (module doc,
/// "Bounding the log writes a connection can cause before a signature is
/// checked"). A real phone never sends two `deploy_response` frames 200ms
/// apart, so only a peer sending them far faster than an approval flow is
/// refused.
const RESPONSE_MIN_INTERVAL: Duration = Duration::from_millis(200);

/// The timings [`serve_card_with_config_and_gate`] runs with, the two
/// directories a verified deploy is installed into, and the watchdog's clock
/// and restarter. [`Self::new`] gives the production values. Tests shorten
/// [`Self::poll_interval`] to observe a push within a second, point
/// [`Self::bin_dir`] and [`Self::pwa_dir`] at a temporary directory (the
/// production paths are root-owned system paths), and replace
/// [`Self::restarter`] with one that restarts no real unit.
#[derive(Clone)]
pub struct CardConfig {
    pub poll_interval: Duration,
    pub response_min_interval: Duration,
    /// The monotonic clock for the approval interval. Production value:
    /// [`Instant::now`]. It is separate from the watchdog's persisted deadlines.
    pub response_now: Arc<dyn Fn() -> Instant + Send + Sync>,
    pub max_line_bytes: u64,
    /// Where the three server binaries are installed. Production value:
    /// `/usr/local/bin` (see `crate::install::InstallTargets::bin_dir`).
    pub bin_dir: PathBuf,
    /// Where the PWA's static assets are installed. Production value:
    /// `/etc/tunel/pwa` (see `crate::install::InstallTargets::pwa_dir`).
    pub pwa_dir: PathBuf,
    /// The watchdog's clock, used to write a commit deadline and check a commit
    /// against it. Production value: [`watchdog::SystemClock`].
    pub clock: Arc<dyn Clock>,
    /// Restarts the two daemons. Production value:
    /// [`watchdog::SystemctlRestarter`].
    pub restarter: Arc<dyn Restarter>,
    /// The account whose user manager runs `tunel-cp`.
    pub operator: Operator,
}

impl std::fmt::Debug for CardConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CardConfig")
            .field("poll_interval", &self.poll_interval)
            .field("response_min_interval", &self.response_min_interval)
            .field("max_line_bytes", &self.max_line_bytes)
            .field("bin_dir", &self.bin_dir)
            .field("pwa_dir", &self.pwa_dir)
            .finish_non_exhaustive()
    }
}

impl CardConfig {
    /// The production configuration for `operator`: real paths, the real clock,
    /// and a restarter that runs `systemctl`. No default exists, so every
    /// configuration names an operator account.
    pub fn new(operator: Operator) -> Self {
        Self {
            poll_interval: POLL_INTERVAL,
            response_min_interval: RESPONSE_MIN_INTERVAL,
            response_now: Arc::new(Instant::now),
            max_line_bytes: MAX_LINE_BYTES,
            bin_dir: PathBuf::from("/usr/local/bin"),
            pwa_dir: PathBuf::from("/etc/tunel/pwa"),
            clock: Arc::new(watchdog::SystemClock),
            restarter: Arc::new(watchdog::SystemctlRestarter {
                operator: operator.clone(),
            }),
            operator,
        }
    }
}

impl CardConfig {
    /// The watchdog for this configuration over `store` and `gate`. `main` builds
    /// the supervisor's watchdog from the same values, so both use the same
    /// store, gate, paths, clock and restarter.
    pub fn watchdog(&self, store: Arc<Store>, gate: Arc<std::sync::Mutex<()>>) -> Watchdog {
        Watchdog::new(
            store,
            gate,
            self.bin_dir.clone(),
            self.pwa_dir.clone(),
            Arc::clone(&self.clock),
            Arc::clone(&self.restarter),
            self.operator.clone(),
        )
    }
}

struct Shared {
    store: Arc<Store>,
    /// Serializes the whole verify, mint, consume and install sequence in
    /// [`run_response`] against every other `Response` on this socket, on the
    /// same connection or another. In production it is the same `Arc` as
    /// `stage.sock`'s `Shared::cross_socket_gate`, not an equivalent mutex, so a
    /// `cancel` or expiry sweep on `stage.sock` also waits for it. The module
    /// doc's section "The race between `consume_pending` and `stage.sock`'s
    /// `cancel`" describes the window this closes.
    install_gate: Arc<std::sync::Mutex<()>>,
    config: CardConfig,
    /// Runs installs, commits and rollbacks over the same store and gate.
    watchdog: Watchdog,
    /// When a `Response` frame was last passed to `verify_deploy`, across every
    /// connection this server has accepted. A per-connection value was measured
    /// to fail: 25 cycles of connect, one `Response`, disconnect, each with a new
    /// local variable, wrote 25 `log.jsonl` entries in under a second with
    /// `response_min_interval` at the production 200ms. Holding the value per
    /// server bounds the rate at which this process calls `verify_deploy`.
    last_response_at: std::sync::Mutex<Option<Instant>>,
    /// The single root-request slot. `stage.sock` registers requests in it, and
    /// this socket publishes and answers their cards.
    root: Arc<RootSlot>,
}

/// Serves `card.sock` until accepting fails (in practice when the daemon
/// shuts down and the socket has been removed). Each accepted connection runs
/// in its own task. Production has one peer, `tunneld`, but nothing here
/// assumes it.
///
/// This is the only entry point into the server, with no wrapper that
/// supplies a default config or a private gate. A wrapper that created its
/// own gate would be a way for `main.rs` to stop sharing the gate with
/// `crate::stage::serve_stage_with_config_and_gate`, whose doc comment
/// explains why the shared gate is required. Every caller passes its gate
/// explicitly: `main.rs` the shared `Arc`, and a test in `tests/card.rs` that
/// needs a private one passes `Arc::new(std::sync::Mutex::new(()))`.
///
/// `root` is the slot `crate::stage::serve_stage_with_config_and_gate`
/// registers requests in. `main.rs` passes one `Arc` to both servers.
pub async fn serve_card_with_config_and_gate(
    store: Arc<Store>,
    listener: UnixListener,
    config: CardConfig,
    cross_socket_gate: Arc<std::sync::Mutex<()>>,
    root: Arc<RootSlot>,
) {
    let watchdog = config.watchdog(Arc::clone(&store), Arc::clone(&cross_socket_gate));
    let shared = Arc::new(Shared {
        store,
        install_gate: cross_socket_gate,
        config,
        watchdog,
        last_response_at: std::sync::Mutex::new(None),
        root,
    });
    loop {
        let (stream, _addr) = match listener.accept().await {
            Ok(pair) => pair,
            Err(err) => {
                tracing::warn!(error = %err, "card.sock: accept failed; stopping");
                return;
            }
        };
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            handle_connection(shared, stream).await;
        });
    }
}

/// One `card.sock` connection: send the current state, start a poller for
/// later changes, and read frames until the peer closes the connection or
/// sends something this module refuses. The module doc's section "Each new
/// connection receives the current state first" says why the state is sent
/// before anything is read.
async fn handle_connection(shared: Arc<Shared>, stream: UnixStream) {
    let (read_half, write_half) = stream.into_split();
    let (tx, rx) = mpsc::channel::<UpdaterToTun>(32);

    let writer_handle = tokio::spawn(write_loop(write_half, rx));
    // Subscribed before the pending card is read, so a root change in
    // between is sent (perhaps twice) rather than lost.
    let root_events = shared.root.subscribe();

    let store_for_initial = Arc::clone(&shared.store);
    let clock_for_initial = Arc::clone(&shared.config.clock);
    let initial = tokio::task::spawn_blocking(move || {
        current_publishable_state(&store_for_initial, clock_for_initial.now_ms())
    })
    .await
    .unwrap_or_else(|join_err| {
        tracing::error!(error = %join_err, "card.sock: reading the initial state panicked");
        None
    });
    if let Some(frame) = initial.clone() {
        if tx.send(frame).await.is_err() {
            // The writer task has ended (a write failed, or the peer closed
            // before anything was sent).
            drop(tx);
            let _ = writer_handle.await;
            return;
        }
    }

    // After the deploy state, the root card if one is waiting, or the
    // `running` result if an approved command is still running: the two are
    // independent, and a root card is never a deploy state.
    let root_now = match shared.root.pending_card() {
        Some(card) => Some(UpdaterToTun::RootCard(card)),
        None => shared.root.running_result().map(UpdaterToTun::RootResult),
    };
    if let Some(frame) = root_now {
        if tx.send(frame).await.is_err() {
            drop(tx);
            let _ = writer_handle.await;
            return;
        }
    }

    let poller_handle = tokio::spawn(poll_loop(Arc::clone(&shared), tx.clone(), initial));
    let root_handle = tokio::spawn(forward_root_events(root_events, tx.clone()));

    read_loop(read_half, Arc::clone(&shared), tx.clone()).await;

    // `read_loop` returns only when the connection is over: clean EOF, a
    // read error, or a refused frame.
    poller_handle.abort();
    root_handle.abort();
    drop(tx);
    let _ = writer_handle.await;
}

/// Sends every root card and result the slot publishes to this connection.
/// It runs beside [`poll_loop`] and never passes through its deploy state.
async fn forward_root_events(
    mut events: tokio::sync::broadcast::Receiver<UpdaterToTun>,
    tx: mpsc::Sender<UpdaterToTun>,
) {
    use tokio::sync::broadcast::error::RecvError;
    loop {
        match events.recv().await {
            Ok(frame) => {
                if tx.send(frame).await.is_err() {
                    return;
                }
            }
            Err(RecvError::Lagged(missed)) => {
                tracing::warn!(missed, "card.sock: a connection fell behind on root events");
            }
            Err(RecvError::Closed) => return,
        }
    }
}

/// Writes each frame from `rx` as one NDJSON line. Returns when a write fails
/// or the channel closes, which happens when [`handle_connection`] drops the
/// last sender after `read_loop` ends.
async fn write_loop(mut writer: OwnedWriteHalf, mut rx: mpsc::Receiver<UpdaterToTun>) {
    while let Some(frame) = rx.recv().await {
        let mut line = match serde_json::to_string(&frame) {
            Ok(s) => s,
            Err(err) => {
                tracing::error!(error = %err, "card.sock: could not serialize an outgoing frame");
                continue;
            }
        };
        line.push('\n');
        if let Err(err) = writer.write_all(line.as_bytes()).await {
            tracing::warn!(error = %err, "card.sock: write failed; ending connection");
            return;
        }
        if let Err(err) = writer.flush().await {
            tracing::warn!(error = %err, "card.sock: flush failed; ending connection");
            return;
        }
    }
}

/// Polls [`current_publishable_state`] every `shared.config.poll_interval`
/// and sends it when it differs from the last state sent on this connection.
/// `last` starts as the state [`handle_connection`] already sent, so the
/// first tick does not send it again.
///
/// A change to `None` is not sent. That happens when `cancel` or expiry clears
/// the pending stage and the log has no `Installed` or `RolledBack` entry to
/// report. No [`UpdaterToTun`] variant means "nothing is pending", so there is
/// no frame for it. A phone that already shows the card keeps showing it
/// until its `expires_at` passes or a later frame replaces it.
async fn poll_loop(
    shared: Arc<Shared>,
    tx: mpsc::Sender<UpdaterToTun>,
    mut last: Option<UpdaterToTun>,
) {
    let mut interval = tokio::time::interval(shared.config.poll_interval);
    loop {
        interval.tick().await;
        let store = Arc::clone(&shared.store);
        let clock = Arc::clone(&shared.config.clock);
        let current = match tokio::task::spawn_blocking(move || {
            current_publishable_state(&store, clock.now_ms())
        })
        .await
        {
            Ok(state) => state,
            Err(join_err) => {
                tracing::error!(error = %join_err, "card.sock: state poll panicked");
                continue;
            }
        };
        if current != last {
            if let Some(frame) = current.clone() {
                if tx.send(frame).await.is_err() {
                    return;
                }
            }
            last = current;
        }
    }
}

/// Reads NDJSON [`TunToUpdater`] frames until the peer closes the connection,
/// a read fails, a line exceeds `shared.config.max_line_bytes` without a
/// newline, or a line does not parse as a known frame. The last three close
/// the connection without trying to resynchronize, so a malformed stream
/// cannot reach `verify_deploy` repeatedly (module doc, "Bounding the log
/// writes a connection can cause before a signature is checked").
async fn read_loop(read_half: OwnedReadHalf, shared: Arc<Shared>, tx: mpsc::Sender<UpdaterToTun>) {
    let mut reader = BufReader::new(read_half);
    loop {
        let mut line = Vec::new();
        let read = {
            let mut limited = (&mut reader).take(shared.config.max_line_bytes + 1);
            limited.read_until(b'\n', &mut line).await
        };
        let n = match read {
            Ok(n) => n,
            Err(err) => {
                tracing::warn!(error = %err, "card.sock: read failed; ending connection");
                return;
            }
        };
        if n == 0 {
            return; // clean EOF: the peer closed its write half.
        }
        if !line.ends_with(b"\n") {
            tracing::warn!(
                cap = shared.config.max_line_bytes,
                "card.sock: a line exceeded the cap without a newline, or the stream ended \
                 mid-line; ending connection"
            );
            return;
        }
        line.pop();
        if line.iter().all(u8::is_ascii_whitespace) {
            continue; // tolerate a stray blank line between frames
        }
        let text = match std::str::from_utf8(&line) {
            Ok(t) => t,
            Err(err) => {
                tracing::warn!(error = %err, "card.sock: a line was not valid UTF-8; ending connection");
                return;
            }
        };
        let frame: TunToUpdater = match serde_json::from_str(text) {
            Ok(f) => f,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    line = %text,
                    "card.sock: a line was not a recognised frame; ending connection"
                );
                return;
            }
        };
        handle_frame(Arc::clone(&shared), frame, &tx).await;
    }
}

async fn handle_frame(shared: Arc<Shared>, frame: TunToUpdater, tx: &mpsc::Sender<UpdaterToTun>) {
    match frame {
        TunToUpdater::Enroll {
            device_id,
            deploy_pub,
            nonce,
        } => handle_enroll(shared, device_id, deploy_pub, nonce, tx).await,
        TunToUpdater::Response {
            device_id: _,
            payload,
        } => {
            handle_response(shared, payload, tx).await;
        }
        TunToUpdater::Commit {
            device_id,
            request_id,
        } => handle_commit(shared, device_id, request_id, tx).await,
        TunToUpdater::RootResponse {
            device_id: _,
            payload,
        } => handle_root_response(shared, payload, tx).await,
    }
}

/// Passes a device's `deploy_commit` to the watchdog, which settles it under
/// the install gate. Only an accepted commit is answered on this connection.
/// Other connections send the result from the log through their poller.
async fn handle_commit(
    shared: Arc<Shared>,
    device_id: String,
    request_id: String,
    tx: &mpsc::Sender<UpdaterToTun>,
) {
    let outcome =
        tokio::task::spawn_blocking(move || shared.watchdog.commit(&device_id, &request_id)).await;
    match outcome {
        Ok(CommitOutcome::Accepted(result)) => {
            let _ = tx.send(UpdaterToTun::Result(result)).await;
        }
        Ok(CommitOutcome::Repeat | CommitOutcome::Ignored) => {}
        Err(join_err) => {
            tracing::error!(error = %join_err, "card.sock: commit handling panicked");
        }
    }
}

/// Answers a `TunToUpdater::Enroll` with exactly one
/// `UpdaterToTun::Fingerprint` addressed to `device_id` and echoing `nonce`,
/// and with no `Card`. If `ceremony::record_candidate` refuses the key (empty,
/// malformed, or a fingerprint that already names a different candidate),
/// nothing is sent: [`UpdaterToTun`] has no error variant for this frame, so
/// the refusal is logged here and the phone never receives a fingerprint.
/// That failure is safe, because the ceremony depends on the operator
/// comparing a fingerprint they were shown, and none was shown.
async fn handle_enroll(
    shared: Arc<Shared>,
    device_id: String,
    deploy_pub: String,
    nonce: String,
    tx: &mpsc::Sender<UpdaterToTun>,
) {
    let store = Arc::clone(&shared.store);
    let result =
        tokio::task::spawn_blocking(move || ceremony::record_candidate(&store, &deploy_pub)).await;
    match result {
        Ok(Ok(fingerprint)) => {
            let _ = tx
                .send(UpdaterToTun::Fingerprint {
                    device_id,
                    fingerprint,
                    nonce,
                })
                .await;
        }
        Ok(Err(err)) => {
            tracing::warn!(error = %err, device_id = %device_id, "card.sock: enroll candidate refused");
        }
        Err(join_err) => {
            tracing::error!(error = %join_err, "card.sock: enroll handling panicked");
        }
    }
}

/// Verifies a `TunToUpdater::Response` against this daemon's own state and,
/// if it verifies, installs. The process-wide interval
/// ([`Shared::last_response_at`]) is checked before `verify_deploy` is called,
/// because `verify_deploy` writes to `log.jsonl` on success and on refusal.
async fn handle_response(shared: Arc<Shared>, payload: Value, tx: &mpsc::Sender<UpdaterToTun>) {
    if !admit_response(&shared) {
        return;
    }

    let tx = tx.clone();
    let shared_for_blocking = Arc::clone(&shared);
    let join = tokio::task::spawn_blocking(move || {
        // Marked before the gate is taken, so a root approval that finds the
        // gate held can say a deploy is being installed.
        let _installing = shared_for_blocking.root.installing();
        let _guard = shared_for_blocking
            .install_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        run_response(
            &shared_for_blocking.watchdog,
            &shared_for_blocking.root,
            payload,
            &tx,
        );
    })
    .await;
    if let Err(join_err) = join {
        tracing::error!(error = %join_err, "card.sock: response handling panicked");
    }
}

/// Answers a phone's response to a root card, after the same process-wide
/// interval check as a deploy approval. The answer is decided on a blocking
/// thread because it reads the store. A verified approval's command runs on
/// its own thread, so this connection keeps reading frames while it runs.
async fn handle_root_response(
    shared: Arc<Shared>,
    payload: Value,
    tx: &mpsc::Sender<UpdaterToTun>,
) {
    if !admit_response(&shared) {
        return;
    }
    let shared_for_blocking = Arc::clone(&shared);
    let answer = tokio::task::spawn_blocking(move || {
        shared_for_blocking
            .root
            .respond(&payload, &shared_for_blocking.install_gate)
    })
    .await;
    match answer {
        Ok(Some(refused)) => {
            let _ = tx.send(UpdaterToTun::RootResult(refused)).await;
        }
        Ok(None) => {}
        Err(join_err) => {
            tracing::error!(error = %join_err, "card.sock: root response handling panicked");
        }
    }
}

/// Applies the process-wide minimum interval between two approvals of either
/// kind (see [`Shared::last_response_at`]). Returns `false` to refuse without
/// touching the store.
fn admit_response(shared: &Shared) -> bool {
    let now = (shared.config.response_now)();
    {
        let mut last_response_at = shared
            .last_response_at
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(last) = *last_response_at {
            if now.duration_since(last) < shared.config.response_min_interval {
                tracing::warn!(
                    "card.sock: a Response arrived faster than the minimum interval; refusing \
                     without touching the store"
                );
                return false;
            }
        }
        *last_response_at = Some(now);
    }
    true
}

/// The synchronous body of [`handle_response`]. It runs in `spawn_blocking`
/// with `Shared::install_gate` held for its whole duration. Every exit sends
/// exactly one [`DeployResult`] over `tx`. A failed send means the connection
/// has closed, and is ignored.
fn run_response(
    watchdog: &Watchdog,
    root: &RootSlot,
    payload: Value,
    tx: &mpsc::Sender<UpdaterToTun>,
) {
    let store = watchdog.store();
    if root.blocks_install() {
        // A root command holds the slot, or its unit may still be running. The
        // approval is refused before anything is verified, minted or consumed, as
        // in the watchdog check below, so the same approval can be sent again
        // afterwards.
        tracing::warn!("card.sock: approval refused; a root command is running");
        let mut refused = refusal_shell(store, &payload);
        refused.message = ROOT_COMMAND_RUNNING.to_string();
        let _ = tx.blocking_send(UpdaterToTun::Result(refused));
        return;
    }
    if store.watchdog_state_exists() {
        // Only one guarded install at a time: a second would overwrite
        // `previous/`, the only copy of the build a rollback restores. The
        // refusal comes before `verify_deploy`, so nothing is logged, minted or
        // consumed, and the same approval can be sent again later.
        tracing::warn!("card.sock: approval refused; a deploy is still being checked");
        let mut refused = refusal_shell(store, &payload);
        refused.message = "The previous update is still being checked. Approve this one after its result appears."
            .to_string();
        let _ = tx.blocking_send(UpdaterToTun::Result(refused));
        return;
    }
    let verified = match verify::verify_deploy(store, &payload) {
        Ok(v) => v,
        Err(err) => {
            let _ = tx.blocking_send(UpdaterToTun::Result(refusal_result(store, &payload, &err)));
            return;
        }
    };

    let serial = match store.next_serial() {
        Ok(s) => s,
        Err(err) => {
            tracing::error!(
                error = %err,
                request_id = %verified.request_id,
                "card.sock: could not mint an install serial after a verified approval"
            );
            let _ = tx.blocking_send(UpdaterToTun::Result(internal_error_result(
                store,
                &verified.request_id,
                0,
            )));
            return;
        }
    };
    if serial != verified.serial {
        // `crate::verify::VerifiedDeploy::serial` is a peek taken before a serial
        // is minted, and `verify` does not guarantee that a later mint returns the
        // same number. Here it always does: nothing else in this crate calls
        // `Store::next_serial`, and `Shared::install_gate`, held by this
        // function's caller throughout, stops another `Response` from minting
        // concurrently. The branch is a refusal rather than an assertion so that a
        // future second caller of `next_serial` produces a refusal to install
        // under a serial the operator did not sign, not an install under it.
        tracing::error!(
            peeked = verified.serial,
            minted = serial,
            request_id = %verified.request_id,
            "card.sock: minted serial disagreed with the verified approval's serial; refusing \
             rather than installing under an unsigned number"
        );
        let _ = tx.blocking_send(UpdaterToTun::Result(internal_error_result(
            store,
            &verified.request_id,
            serial,
        )));
        return;
    }

    let (_meta, retained) = match store.consume_pending(serial) {
        Ok(pair) => pair,
        Err(err) => {
            tracing::error!(
                error = %err,
                request_id = %verified.request_id,
                "card.sock: could not consume the pending stage after a verified approval"
            );
            let _ = tx.blocking_send(UpdaterToTun::Result(internal_error_result(
                store,
                &verified.request_id,
                serial,
            )));
            return;
        }
    };

    watchdog.install_holding_gate(&verified, retained, &mut |result| {
        let _ = tx.blocking_send(UpdaterToTun::Result(result));
    });
}

/// A [`DeployResult`] for a store failure that is not caused by the approval:
/// a serial mint failure, a consume failure, or the serial mismatch check. The
/// message is fixed and never includes the underlying error's text, which can
/// contain this process's filesystem paths.
fn internal_error_result(store: &Store, request_id: &str, serial: u64) -> DeployResult {
    DeployResult {
        request_id: request_id.to_string(),
        serial,
        outcome: DeployOutcome::Refused,
        message: "an internal error prevented installing this approved build".to_string(),
        candidate_build: None,
        reason: None,
        outstanding_rollback_failure: watchdog::rollback_failure_outstanding(store),
    }
}

/// The [`DeployResult`] for a `verify_deploy` refusal. `request_id` and
/// `serial` are read from `payload` where present, as
/// `verify::record_refusal` reads them, because a malformed payload may not
/// carry valid values for either.
fn refusal_result(store: &Store, payload: &Value, err: &VerifyError) -> DeployResult {
    let mut result = refusal_shell(store, payload);
    result.message = safe_refusal_message(err);
    result
}

/// A `refused` [`DeployResult`] with the `request_id` and `serial` the payload
/// carries, an empty message for the caller to fill, and the store's
/// failed-rollback flag, which every published result carries.
fn refusal_shell(store: &Store, payload: &Value) -> DeployResult {
    let request_id = payload
        .get("request_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let serial = payload.get("serial").and_then(Value::as_u64).unwrap_or(0);
    DeployResult {
        request_id,
        serial,
        outcome: DeployOutcome::Refused,
        message: String::new(),
        candidate_build: None,
        reason: None,
        outstanding_rollback_failure: watchdog::rollback_failure_outstanding(store),
    }
}

/// A refusal message that is safe to send to a device. Each [`VerifyError`]
/// variant's `Display` text contains only fixed strings and `&'static str`
/// field names, except [`VerifyError::StoreError`], which wraps an `anyhow`
/// error whose text can contain this process's filesystem paths (that
/// variant's doc comment says it must never reach a device).
/// `StoreError` is replaced with a generic message. `BadSignature` and
/// `NoPinnedSigner` both become one plain sentence saying the device's deploy
/// key is not trusted. Every other variant's text is sent unchanged, so the
/// phone shows why an approval was refused (expired stage, already spent, and
/// so on).
fn safe_refusal_message(err: &VerifyError) -> String {
    match err {
        VerifyError::StoreError(_) => "an internal error prevented verification".to_string(),
        VerifyError::BadSignature | VerifyError::NoPinnedSigner => {
            "This device's deploy key is not trusted.".to_string()
        }
        other => other.to_string(),
    }
}

/// The state sent first on a new connection, and the value [`poll_loop`]
/// compares between ticks. It is chosen in this order:
///
/// 1. A guarded install (`watchdog.json`) gives `awaiting_commit` while it
///    waits for a device, so a reconnecting `tunneld` (the one the install's
///    restart replaced) receives it. It gives `None` while the phase is still
///    `installing`, because otherwise the log's trailing `Installing` line
///    would be replayed as an unfinished install while the install runs. It
///    also gives `None` once the wait is past its deadline (`now_ms`, from the
///    watchdog's clock): the rollback is then due or running, and sending
///    "checking" then would lead a device that reconnects during the restore
///    to confirm the build being removed.
/// 2. Otherwise, the pending [`DeployCard`] if a stage is quarantined.
/// 3. Otherwise, the most recent result in this store's log: `Installed`,
///    `RolledBack`, `RollbackFailed`, the older `RestartFailed`, or a trailing
///    `Installing` (see below).
/// 4. Otherwise `None`.
///
/// Every card and result carries the failed-rollback flag while
/// `rollback-failed.json` exists, so a later clean rollback or restart does
/// not hide the failure.
///
/// **`Refused` log entries are excluded from the latest result.**
/// `verify::record_refusal` logs every refused `deploy_response` for audit,
/// including a probe that named no real pending request. If the newest such
/// entry were replayed as the current state, a reconnecting phone would show
/// a refusal for a request it never displayed, and a sustained probe could
/// keep the phone's latest result fixed on that probe's refusals. A refusal
/// that matters to the phone is sent live on the connection that carried the
/// approval. It is not replayed to a later connection.
pub fn current_publishable_state(store: &Store, now_ms: u64) -> Option<UpdaterToTun> {
    match store.watchdog_state() {
        Ok(Some(state)) => {
            return match state.phase {
                WatchdogPhase::Awaiting if watchdog::is_past_deadline(&state, now_ms) => None,
                WatchdogPhase::Awaiting => Some(UpdaterToTun::Result(watchdog::awaiting_result(
                    store, &state,
                ))),
                WatchdogPhase::Installing => None,
            };
        }
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(error = %err, "card.sock: watchdog.json unreadable; nothing published");
            return None;
        }
    }
    let outstanding = watchdog::rollback_failure_outstanding(store);
    if let Some(meta) = store.pending() {
        // `Store::pending()` does not check `meta.expires_at`, so an expired
        // stage the sweep has not yet removed can be replayed here. No expiry
        // check is added: the replayed card cannot be approved, because
        // `verify_deploy` checks `expires_at` against the wall clock itself, and
        // `stage.rs`'s sweep removes the stage within one `sweep_interval` tick
        // whether or not anything reconnected. The replayed card therefore
        // fails closed, only not instantly: it cannot be approved, and it
        // stays visible at most that long.
        let serial = match store.peek_next_serial() {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "card.sock: could not read the serial counter for a pending stage; \
                     nothing published this tick"
                );
                return None;
            }
        };
        return Some(UpdaterToTun::Card(card_from_meta(
            &meta,
            serial,
            outstanding,
        )));
    }
    let entries = match store.log_entries() {
        Ok(e) => e,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "card.sock: could not read log.jsonl for replay; nothing published this tick"
            );
            return None;
        }
    };
    // Scans newest first. `Approved`, `Refused` and `Staged` entries are
    // skipped (see this function's doc comment on `Refused`). The scan stops
    // at the first entry that records how an install ended. A trailing
    // `Installing` with nothing after it and no `watchdog.json` is an install
    // that an updater without the watchdog never finished. It is reported
    // rather than hidden behind an older success.
    entries.into_iter().rev().find_map(|entry| {
        let (reason, message) = entry
            .detail
            .as_deref()
            .map(watchdog::decode_detail)
            .unwrap_or((None, String::new()));
        match entry.event {
            LogEvent::Installed => Some(result_frame(
                &entry,
                DeployOutcome::Installed,
                "installed",
                None,
                outstanding,
            )),
            LogEvent::RolledBack => Some(result_frame(
                &entry,
                DeployOutcome::RolledBack,
                message,
                reason,
                outstanding,
            )),
            LogEvent::RollbackFailed => Some(result_frame(
                &entry,
                DeployOutcome::RollbackFailed,
                message,
                reason,
                outstanding,
            )),
            LogEvent::RestartFailed => Some(result_frame(
                &entry,
                DeployOutcome::Refused,
                entry
                    .detail
                    .clone()
                    .unwrap_or_else(|| "a restart failed after install".to_string()),
                None,
                outstanding,
            )),
            LogEvent::Installing => Some(result_frame(
                &entry,
                DeployOutcome::Refused,
                "An install started and did not finish. This machine's binaries may be inconsistent. Check the updater's own log."
                    .to_string(),
                None,
                outstanding,
            )),
            LogEvent::Approved | LogEvent::Refused | LogEvent::Staged => None,
            // Root command entries never represent the deploy state.
            LogEvent::RootRan | LogEvent::RootDeclined | LogEvent::RootRefused => None,
        }
    })
}

/// Builds the `Result` frame [`current_publishable_state`] replays for
/// `entry`. Every caller passes a non-empty `message`, so that a replayed
/// `Installed` entry written without a `detail` says `"installed"`, as the
/// live result does.
fn result_frame(
    entry: &LogEntry,
    outcome: DeployOutcome,
    message: impl Into<String>,
    reason: Option<String>,
    outstanding_rollback_failure: bool,
) -> UpdaterToTun {
    UpdaterToTun::Result(DeployResult {
        request_id: entry.request_id.clone(),
        serial: entry.serial.unwrap_or(0),
        outcome,
        message: message.into(),
        candidate_build: None,
        reason,
        outstanding_rollback_failure,
    })
}

/// The card for a pending stage. `watchdog` is always true because this
/// updater runs every install under the watchdog.
/// `previous_rollback_failed` is the failed-rollback flag.
fn card_from_meta(meta: &StagedMeta, serial: u64, previous_rollback_failed: bool) -> DeployCard {
    let short_hash: String = meta.sha256.chars().take(SHORT_HASH_LEN).collect();
    DeployCard {
        request_id: meta.request_id.clone(),
        bundle_sha256: meta.sha256.clone(),
        short_hash,
        serial,
        targets: meta.targets.clone(),
        staged_at: meta.staged_at,
        expires_at: meta.expires_at,
        provenance: meta.provenance.clone(),
        claimed_commit: meta.claimed_commit.clone(),
        claimed_summary: meta.claimed_summary.clone(),
        watchdog: true,
        previous_rollback_failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The refusal for an approval no pinned signer verifies is one plain
    /// sentence on the phone, and the error's own text is kept for logs.
    #[test]
    fn an_untrusted_deploy_key_reads_as_one_plain_sentence() {
        assert_eq!(
            safe_refusal_message(&VerifyError::BadSignature),
            "This device's deploy key is not trusted."
        );
        assert!(VerifyError::BadSignature
            .to_string()
            .contains("inner signature"));
    }

    /// With no pinned signer, the phone shows the same sentence.
    #[test]
    fn no_pinned_signer_reads_as_the_same_sentence() {
        assert_eq!(
            safe_refusal_message(&VerifyError::NoPinnedSigner),
            "This device's deploy key is not trusted."
        );
    }

    #[test]
    fn other_refusals_keep_their_text() {
        assert_eq!(
            safe_refusal_message(&VerifyError::RequestSpent),
            VerifyError::RequestSpent.to_string()
        );
    }
}
