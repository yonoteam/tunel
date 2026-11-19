//! `card.sock` — the one door `tunneld` is meant to knock on.
//!
//! Unlike `stage.sock` (`crate::stage`), which is one short-lived connection
//! per request, `card.sock` is a single long-lived duplex link: `tunneld`
//! connects once at its own startup and stays connected, subscribing to
//! whatever this daemon has to say and forwarding the device frames
//! (`deploy_response`, `deploy_enroll`, and `deploy_commit`) back over it. Both directions carry
//! newline-delimited JSON, one [`UpdaterToTun`] or [`TunToUpdater`] value per
//! line, matching `#[serde(tag = "op", ...)]`'s own shape.
//!
//! ## Why this socket does not authenticate its caller itself
//!
//! Nothing in this module checks `SO_PEERCRED` or anything like it. The
//! authentication for this whole channel is the socket's own file mode —
//! `main.rs` binds it `0660 root:tunneld`, reachable by the `tunneld` service
//! user and by nothing running as the operator (residents included) — never a
//! check this module performs itself. That is a deliberate difference from
//! `stage.sock`, which is documented as open to any process running as the
//! operator's UID and therefore reads every byte as attacker-influenced.
//! **This module still does not trust a connection's identity for anything
//! that actually authorizes an install**: a `Response` frame is only ever
//! acted on if [`crate::verify::verify_deploy`] accepts its inner signature
//! against a pinned key, regardless of which process the bytes arrived from —
//! so even a connection that reached this socket despite a misconfigured
//! permission (the shape `tests/card.rs`'s adversarial test drives directly,
//! since a test process cannot itself create the `tunneld` system group) gets
//! nowhere without a signature nothing on this machine but an enrolled,
//! promoted phone key can produce.
//!
//! ## On every fresh connection, this daemon's state is replayed first
//!
//! `tunneld` itself restarts as the very last step of a successful install
//! (`crate::install`'s module doc, "Ordering", point 7) — which means the
//! `card.sock` connection an install's own `Response` frame arrived on is
//! *itself* severed by that install succeeding. A freshly restarted `tunneld`
//! reconnects with an empty ring and no memory of what it missed; a trace channel's
//! backlog after a restart has to come from
//! durable state, never from an in-memory subscription that assumes nothing
//! happened while it was down. [`handle_connection`] therefore sends the
//! current publishable state — see [`current_publishable_state`] — as the
//! very first thing on every connection, before reading anything the peer
//! sends: the pending [`DeployCard`] if a stage is quarantined right now,
//! otherwise the most recent completed [`DeployResult`] this store's own log
//! actually recorded (see that function's own doc comment for which
//! entries count, and why a bare `Refused` entry is excluded). A connection is also polled afterward (`Shared`'s
//! `poll_interval`) so a stage landing on `stage.sock`, or an install
//! completing, reaches an *already-connected* `tunneld` without waiting for
//! it to reconnect.
//!
//! ## The install runs under the watchdog
//!
//! [`run_response`] verifies, mints and consumes, then hands the install to
//! `crate::watchdog`, which copies the live build aside, writes
//! `watchdog.json`, installs, restarts `tunel-cp` then `tunneld` (each under
//! its own time limit), and only then publishes `awaiting_commit`. The
//! `tunneld` restart drops the connection the approval arrived on, so the
//! `awaiting_commit` a device sees normally reaches it through the *next*
//! connection's replay ([`current_publishable_state`]). A device's
//! `deploy_commit` arrives as [`TunToUpdater::Commit`] and is settled by
//! `crate::watchdog::Watchdog::commit` under the same install gate. While
//! `watchdog.json` exists, an approval is refused before anything is
//! verified, minted or consumed.
//!
//! ## Bounding what a connection can make this process log before any signature is checked
//!
//! `crate::verify::verify_deploy` appends a `Refused` line to `log.jsonl` for
//! *every* malformed or forged `deploy_response` — deliberately, so a probe
//! against the approval channel leaves a durable trace (see that module's own
//! doc). Once this module makes that function reachable from a live
//! `card.sock` connection, a caller that never stops sending malformed
//! `Response` frames grows that file without bound, before any signature is
//! ever checked — the cheapest possible cost for an attacker to impose.
//! Nothing in `store.rs` rate-limits or evicts `log.jsonl` (it is an
//! append-only audit trail by design; see that module's own doc), so the fix
//! belongs at the point a caller is actually handed the ability to trigger a
//! write: [`read_loop`] closes the connection outright on the first frame
//! that fails to parse rather than tolerating a stream of them, and a
//! **process-wide minimum inter-`Response` interval**
//! ([`CardConfig::response_min_interval`], held in [`Shared::
//! last_response_at`]) refuses (without ever calling `verify_deploy`, so
//! without appending anything) a `Response` arriving faster than that — one
//! durable line per real approval attempt, not one per byte a hostile peer
//! cares to send. **This is deliberately process-wide, not per-connection:**
//! an earlier, per-connection version was measured directly (25 connect-
//! one-`Response`-disconnect cycles, each resetting a fresh local clock,
//! produced 25 log lines in under a second even at production's 200ms
//! interval) — reconnecting must not reset the
//! clock. This bounds *this module's own* contribution to the growth rate;
//! it does not add rotation or a cap to `log.jsonl` itself.
//!
//! ## Closing the race between `consume_pending` and `stage.sock`'s `cancel`
//!
//! `crate::stage`'s own module doc originally stated its `Shared::gate`
//! serializes `stage.sock`'s own callers against each other and cannot reach
//! across to a concurrent `card.sock` caller — that gap was real, not
//! merely theoretical: if `handle_cancel` (or the
//! expiry sweep) removes a stage's `.meta` in the exact window after
//! `consume_pending` has moved its bundle into `installed/` but before
//! `consume_pending` has removed the `.meta` itself, `consume_pending`
//! returns `Err`, the phone is told "an internal error", the serial already
//! minted for it is burned, and `installed/<serial>.bundle` is left on disk
//! with no `Installed` entry and nothing that ever sweeps it — a genuine
//! corruption path, not the "robustness gap, not corruption" framing
//! `clear_pending`'s own transient-I/O-error account describes for the
//! ordinary case.
//!
//! **Closed for real, not merely narrowed.**
//! [`Shared::install_gate`] is now the *same* `Arc<std::sync::Mutex<()>>`
//! `crate::stage::Shared::cross_socket_gate` holds — one lock, shared
//! between the two servers, constructed once by `main.rs` and handed to
//! both via [`serve_card_with_config_and_gate`] and `crate::stage::
//! serve_stage_with_config_and_gate`. [`run_response`] holds it for its
//! whole verify -> mint -> consume -> install sequence (which is also what
//! already closed the *narrower* same-socket race between two concurrent
//! `Response` frames, including the gap `crate::verify::VerifiedDeploy
//! ::serial`'s own doc comment names between a peeked and a minted serial —
//! see [`run_response`]'s own comment on the point it re-checks that gap is
//! actually closed); `stage.rs`'s `handle_cancel` and its expiry sweep now
//! hold the same lock around their own `clear_pending` call alone (not their
//! whole handler), so a `cancel` or a sweep tick arriving at any point during
//! an in-flight install waits for the whole sequence to finish before it can
//! even attempt `clear_pending`. `tests/card.rs`'s
//! `cancel_is_blocked_by_the_cross_socket_gate_for_the_whole_install`
//! demonstrates this deterministically — a `cancel` issued while an install
//! is in flight cannot complete until the install's own `Result` has already
//! been delivered — replacing an earlier, purely observational test that
//! would have held under many broken implementations just as easily.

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
/// [`DeployCard::short_hash`] carries. Display only — the signature never
/// covers this field (see `proto::update`'s module doc) — chosen wider than
/// a signer-key fingerprint's 8 characters (that one the desk compares by
/// eye and must stay short to type/read) since a bundle hash is never
/// compared by eye at all, only shown for later audit correlation against
/// `log.jsonl`.
const SHORT_HASH_LEN: usize = 12;

/// [`CardConfig::new`]'s cap on a single NDJSON line this module will
/// read before refusing the connection. Wide enough for a [`DeployCard`]
/// carrying every target this crate can ever produce (four) plus generous
/// claimed-commit/summary text, nowhere near
/// [`crate::bundle::MAX_BUNDLE_BYTES`] — this socket never carries bundle
/// bytes, only metadata.
const MAX_LINE_BYTES: u64 = 64 * 1024;

/// [`CardConfig::new`]'s poll interval — see the module doc's "fresh
/// connection" section. Short enough that a stage landing on `stage.sock`
/// while `tunneld` is already connected reaches the phone without a
/// perceptible delay; cheap enough (`Store::pending`/`Store::log_entries` are
/// small, local reads) that polling this often costs nothing measurable.
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// [`CardConfig::new`]'s minimum spacing between two `Response` frames
/// this module will actually run [`crate::verify::verify_deploy`] for on one
/// connection — see the module doc's "Bounding what a connection can make
/// this process log" section. A real phone
/// never sends two `deploy_response`s a second apart; this only ever bites a
/// connection sending them far faster than any real approval flow could.
const RESPONSE_MIN_INTERVAL: Duration = Duration::from_millis(200);

/// The timing knobs [`serve_card_with_config_and_gate`] runs under, plus the two
/// install target directories a verified deploy is actually installed into.
/// [`Self::new`] gives the production values; a test shortens [`Self::
/// poll_interval`] to observe a push without waiting a full second, and
/// always overrides [`Self::bin_dir`]/[`Self::pwa_dir`] to a temp directory —
/// production's are root-owned real system paths no test may write to — and
/// replaces [`Self::restarter`] with one that touches no real unit.
#[derive(Clone)]
pub struct CardConfig {
    pub poll_interval: Duration,
    pub response_min_interval: Duration,
    /// The monotonic clock used for approval admission. Real value:
    /// [`Instant::now`]; independent of the watchdog's persisted deadlines.
    pub response_now: Arc<dyn Fn() -> Instant + Send + Sync>,
    pub max_line_bytes: u64,
    /// Where the three server binaries are installed. Real value:
    /// `/usr/local/bin` — see `crate::install::InstallTargets::bin_dir`.
    pub bin_dir: PathBuf,
    /// Where the PWA's static assets are installed. Real value:
    /// `/etc/tunel/pwa` — see `crate::install::InstallTargets::pwa_dir`.
    pub pwa_dir: PathBuf,
    /// The watchdog's clock: the deadline it writes and checks a commit
    /// against. Real value: [`watchdog::SystemClock`].
    pub clock: Arc<dyn Clock>,
    /// What restarts the two daemons. Real value:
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
    /// The production configuration for `operator`: real paths, the real
    /// clock, and a restarter that runs `systemctl`. There is no default
    /// without an account, so an operator-less configuration cannot exist.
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
    /// The watchdog this configuration describes, over `store` and `gate`.
    /// `main` builds the supervisor's from the same values, so the two share
    /// the store, the gate, the paths, the clock and the restarter.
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

/// State shared by every connection [`serve_card_with_config_and_gate`] accepts.
struct Shared {
    store: Arc<Store>,
    /// Serializes the whole verify -> mint -> consume -> install sequence in
    /// [`run_response`] against every other call reaching it through this
    /// socket (whether on the same connection or a concurrent one) — see the
    /// module doc's "Closing the race between `consume_pending` and
    /// `stage.sock`'s `cancel`" section for exactly what this does and
    /// does not close. **Shared with `stage.sock`'s own `Shared::
    /// cross_socket_gate`** in production (`serve_card_with_config_and_gate`,
    /// which `main.rs` calls) — the same `Arc`, not merely an equivalent
    /// mutex — closing the residue left by the narrower, process-local
    /// version of this gate: see `crate::stage::
    /// serve_stage_with_config_and_gate`'s doc comment for the exact
    /// corruption window this closes.
    install_gate: Arc<std::sync::Mutex<()>>,
    config: CardConfig,
    /// Runs installs, commits and rollbacks; holds the same store and gate.
    watchdog: Watchdog,
    /// The last time a `Response` frame was actually handed to
    /// `verify_deploy`, across **every** connection this server has ever
    /// accepted — not per-connection. An earlier, per-connection version
    /// was measured directly: 25 connect ->
    /// one-`Response` -> disconnect cycles, each opening a fresh connection
    /// (and so a fresh local variable), produced 25 `log.jsonl` entries in
    /// under a second even with `response_min_interval` set to production's
    /// 200ms — reconnecting reset the clock every time. Held here instead,
    /// this server-wide, so the limiter actually bounds the rate at which
    /// *this process* calls `verify_deploy`, which is what the module doc's
    /// "Bounding what a connection can make this process log" section
    /// claims it does.
    last_response_at: std::sync::Mutex<Option<Instant>>,
    /// The one root-request slot, shared with `stage.sock`, which registers
    /// the cards this socket publishes and answers.
    root: Arc<RootSlot>,
}

/// Serves `card.sock` until the listener itself errs out (in practice, the
/// daemon shutting down and the socket having been removed out from under
/// it). Accepts any number of connections, each handled independently and
/// concurrently — in production exactly one (`tunneld`) is ever expected, but
/// nothing here assumes that.
///
/// **The only entry point into this server — no config-defaults or
/// private-gate convenience wrappers exist beside it.** An earlier version
/// had `serve_card`/`serve_card_with_config` siblings that minted their own
/// private, unshared cross-socket gate; each was a route `main.rs` could
/// have been rewired through by mistake, silently un-sharing the gate
/// `crate::stage::serve_stage_with_config_and_gate`'s doc comment explains
/// is load-bearing — the same posture `crate::store::Store`'s own module
/// doc records for why `retain_installed` was made private rather than
/// merely documented against, taken one step further here since a
/// `pub(crate)` version would still have been unreachable from `main.rs`
/// (a separate crate) while remaining dead code inside this one. Every
/// caller, production and test alike, now names its own gate explicitly:
/// `main.rs` its one real shared `Arc`, and each test in `tests/card.rs`
/// that needs a private one constructs `Arc::new(std::sync::Mutex::new(()))`
/// itself.
///
/// `root` is the same slot `crate::stage::serve_stage_with_config_and_gate`
/// registers requests in; `main.rs` hands both servers one `Arc`.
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

/// One `card.sock` connection's whole lifetime: send the current state,
/// start a poller for later changes, and read frames until the peer closes
/// the connection or sends something this module refuses. See the module
/// doc's "fresh connection" section for why the initial send happens before
/// anything is read.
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
            // The writer task is already gone (a write failed instantly, or
            // the peer closed before we could send anything at all) —
            // nothing left to do on this connection.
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

    // The reader loop only returns once the connection is over (clean EOF,
    // a read error, or a frame this module refused to keep parsing after).
    // Nothing more will ever be read or usefully sent on it.
    poller_handle.abort();
    root_handle.abort();
    drop(tx);
    let _ = writer_handle.await;
}

/// Sends every root card and result the slot publishes to this connection,
/// beside (never through) [`poll_loop`]'s deploy state.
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

/// Drains `rx` and writes each frame as one NDJSON line, returning as soon as
/// a write fails or the channel closes (every sender dropped, which
/// [`handle_connection`] does once the reader loop ends).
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
/// and pushes it when it changes from what this connection last knew about —
/// see the module doc's "fresh connection" section. `last` is seeded with
/// whatever [`handle_connection`] already sent as the connection's initial
/// state, so the first tick here never re-sends it.
///
/// A transition to `None` (the pending stage cleared — by `cancel` or expiry
/// — with no prior `Installed`/`RolledBack` entry to fall back to reporting)
/// is deliberately **not** pushed: neither [`UpdaterToTun`] variant means
/// "nothing is pending any more," so there is no frame to send for it. A
/// phone that already rendered the card keeps showing it until its own
/// `expires_at` passes or a later frame supersedes it — a named limitation,
/// not a silently accepted one; see the task report.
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

/// Reads NDJSON [`TunToUpdater`] frames from `read_half` until the peer
/// closes the connection, a read fails, a line exceeds
/// `shared.config.max_line_bytes` without a newline, or a line does not
/// parse as a recognised frame. Every one of those last three ends the
/// connection outright rather than trying to resynchronize — see the module
/// doc's "Bounding what a connection can make this process log" section
/// for why tolerating a stream of malformed
/// input here is exactly the cost this module exists to bound.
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

/// Dispatches one parsed [`TunToUpdater`] frame.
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

/// A device's `deploy_commit`, settled by the watchdog under the install
/// gate. Only an accepted commit answers on this connection; every other
/// connection learns of it from the log through its poller.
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

/// A `TunToUpdater::Enroll` produces exactly one `UpdaterToTun::Fingerprint`
/// addressed to `device_id`, echoing `nonce`, and no `Card` — the mutation
/// this module's own failing-state test pins. A candidate
/// `ceremony::record_candidate` refuses (an empty or malformed key,
/// or a fingerprint collision with a different existing candidate) produces
/// no reply at all: [`UpdaterToTun`] has no error variant for this frame
/// kind, so a refused enrollment is logged server-side and the phone simply
/// never receives a fingerprint to compare — a safe, if silent, failure mode,
/// since the ceremony's whole security property is the operator comparing a
/// fingerprint they were actually shown, never proceeding on the strength of
/// one that never arrived.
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

/// A `TunToUpdater::Response`: verify it against this daemon's own state and,
/// if it verifies, install. Rate-limited across the whole process — see
/// [`Shared::last_response_at`] and the module doc's "Bounding what a
/// connection can make this process log" section —
/// before `verify_deploy` (and the `log.jsonl` write it makes on every path,
/// success or refusal) is ever reached.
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

/// A phone's answer to a root card, behind the same process-wide interval
/// as a deploy approval. The answer is decided on a blocking thread (it
/// reads the store), and a verified approval's command runs on a thread of
/// its own, so this reader goes on reading while it runs.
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

/// The process-wide minimum interval between two approvals of either kind
/// — see [`Shared::last_response_at`]. `false` means refuse without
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

/// The synchronous body of [`handle_response`], run inside `spawn_blocking`
/// with `Shared::install_gate` already held for its whole duration. Every
/// exit pushes exactly one [`DeployResult`] over `tx` (best-effort — a send
/// failure means the connection is already gone, nothing more to do).
fn run_response(
    watchdog: &Watchdog,
    root: &RootSlot,
    payload: Value,
    tx: &mpsc::Sender<UpdaterToTun>,
) {
    let store = watchdog.store();
    if root.blocks_install() {
        // A root command holds the slot, or its unit may be running. Refused
        // before anything is verified, minted or consumed, like the guarded
        // install below, so the same approval can be sent again afterwards.
        tracing::warn!("card.sock: approval refused; a root command is running");
        let mut refused = refusal_shell(store, &payload);
        refused.message = ROOT_COMMAND_RUNNING.to_string();
        let _ = tx.blocking_send(UpdaterToTun::Result(refused));
        return;
    }
    if store.watchdog_state_exists() {
        // One guarded install at a time: a second would overwrite
        // `previous/`, the only copy of the build a rollback restores.
        // Refused before `verify_deploy`, so nothing is logged, minted or
        // consumed and the same approval can be sent again later.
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
        // `crate::verify::VerifiedDeploy::serial`'s own doc comment names
        // this exact gap: it is a *peek*, taken before a serial was actually
        // minted, and nothing in that module guarantees a later mint returns
        // the same number. This daemon closes the gap by construction for
        // this one call site — nothing else in this crate calls
        // `Store::next_serial`, and `Shared::install_gate` (held by this
        // function's caller for its whole duration) means no other
        // `Response` on this socket can mint one concurrently — so this
        // branch should be unreachable. It stays as a hard refusal rather
        // than an assertion: if a future change ever reintroduces a second
        // caller of `next_serial`, this is a refusal to install under a
        // serial the operator's signature never named, not a silent
        // divergence.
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

/// A [`DeployResult`] for a store-side failure that is not the approval's own
/// fault (a serial mint failure, a consume failure, or the defensive serial
/// mismatch guard) — never carries the underlying error's own text; see
/// [`run_response`]'s comment on why.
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

/// Builds the [`DeployResult`] a `verify_deploy` refusal produces.
/// `request_id`/`serial` are read best-effort straight off `payload` —
/// matching `verify::record_refusal`'s own posture — since a malformed
/// payload may never have had a well-formed value for either.
fn refusal_result(store: &Store, payload: &Value, err: &VerifyError) -> DeployResult {
    let mut result = refusal_shell(store, payload);
    result.message = safe_refusal_message(err);
    result
}

/// A `refused` [`DeployResult`] naming whatever `request_id`/`serial` the
/// payload carries, with an empty message for the caller to fill, and the
/// failed-rollback flag as the store has it — every published result
/// carries it.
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

/// A message safe to send to a device. Every [`VerifyError`] variant's own
/// `Display` text names only fixed strings and `&'static str` field names —
/// **except** [`VerifyError::StoreError`], whose wrapped text is an `anyhow`
/// error's `Display` output and can carry this process's own filesystem
/// paths (see that variant's own doc comment, which states plainly it must
/// never reach a device). That one variant is replaced with a generic
/// message here; every other variant's own text is forwarded verbatim, so a
/// phone sees *why* an approval was refused — wrong signature, expired
/// stage, already spent, and so on.
fn safe_refusal_message(err: &VerifyError) -> String {
    match err {
        VerifyError::StoreError(_) => "an internal error prevented verification".to_string(),
        VerifyError::BadSignature | VerifyError::NoPinnedSigner => {
            "This device's deploy key is not trusted.".to_string()
        }
        other => other.to_string(),
    }
}

/// The state a fresh connection is sent first, and what [`poll_loop`]
/// watches for changes in, in this order:
///
/// 1. a guarded install (`watchdog.json`): `awaiting_commit` while it waits
///    for a device, so a redialling `tunneld` — the one the install's own
///    restart just replaced — learns of it; and **nothing** while it is
///    still `installing`, since the log's trailing `Installing` line would
///    otherwise replay as a half-finished install while it is being done.
///    **Nothing** too once the wait is past its deadline (`now_ms`, from the
///    watchdog's own clock): the rollback is then due or under way, and
///    re-announcing "checking" over it would send a device that reconnects
///    during the restore to the build being taken away;
/// 2. the pending [`DeployCard`] if a stage is quarantined right now;
/// 3. the most recent result this store's log records — `Installed`,
///    `RolledBack`, `RollbackFailed`, or the older `RestartFailed` and a
///    trailing `Installing` (see below);
/// 4. otherwise `None`.
///
/// Every card and result carries the failed-rollback flag while
/// `rollback-failed.json` exists, so a later clean rollback or a restart
/// cannot hide it.
///
/// **Deliberately excludes `Refused` log entries from the "latest Result"
/// reading.** `verify::record_refusal` durably logs every refused
/// `deploy_response` — including a hostile probe that never named a real
/// pending request — for audit (see that module's own doc). If this function
/// treated the newest such entry as "the current state," a connection
/// reconnecting after a probe would show the phone a refusal for a request it
/// never actually saw, and a sustained probe could keep the phone's own
/// "latest result" view permanently stuck on someone else's noise. A
/// refusal that *does* matter to the phone is still delivered — over the
/// live connection it was refused on — it is simply not treated as durable
/// state to replay to a *different*, later connection.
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
        // `Store::pending()` does not itself consult `meta.expires_at` --
        // an expired-but-not-yet-swept stage can still be replayed here.
        // This is intentionally left alone rather than duplicating the
        // expiry check: the replayed card cannot be spent (`verify_deploy`
        // re-checks `expires_at` against wall clock independently), and
        // `stage.rs`'s own sweep clears it within one `sweep_interval` tick
        // regardless of whether anything reconnected in the meantime --
        // fails closed, just not instantly. Named here rather than left
        // implicit.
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
    // Scans newest-first, skipping transparently over `Approved`/`Refused`/
    // `Staged` entries (audit noise -- see this function's own doc comment
    // above on why a bare `Refused` must not become "the current state"),
    // but **stopping**, not skipping, at the first entry that says how an
    // install ended. A trailing `Installing` with nothing after it and no
    // `watchdog.json` is an install an earlier updater (one without the
    // watchdog) never finished: it is reported, not hidden behind an older
    // success.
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
            // Root commands are not deploys: their lines never stand for
            // the deploy state.
            LogEvent::RootRan | LogEvent::RootDeclined | LogEvent::RootRefused => None,
        }
    })
}

/// Builds the `Result` frame [`current_publishable_state`]'s replay reports
/// for `entry`. Every call site supplies an explicit, non-empty `message` —
/// an earlier version defaulted to `entry.detail.unwrap_or_default()`,
/// which is an empty string for an `Installed` entry written without a
/// `detail`, so a replayed success carried no message at all where a live
/// one said `"installed"`.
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

/// The card for a pending stage. `watchdog` is always true: this updater
/// runs every install under it. `previous_rollback_failed` is the flag.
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

    /// A phone shows the refusal for an approval no pinned signer verifies
    /// as one plain sentence, while the error's own text stays for logs.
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

    /// With nothing pinned at all, the operator's situation is the same.
    #[test]
    fn no_pinned_signer_reads_as_the_same_sentence() {
        assert_eq!(
            safe_refusal_message(&VerifyError::NoPinnedSigner),
            "This device's deploy key is not trusted."
        );
    }

    /// Every other variant keeps the text it had.
    #[test]
    fn other_refusals_keep_their_text() {
        assert_eq!(
            safe_refusal_message(&VerifyError::RequestSpent),
            VerifyError::RequestSpent.to_string()
        );
    }
}
