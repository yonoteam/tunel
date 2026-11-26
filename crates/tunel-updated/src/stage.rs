//! `stage.sock`: the socket residents use to stage a build and to ask for a
//! root command.
//!
//! The daemon's other two sockets are reachable only by `tunneld`
//! (`card.sock`) and by root (`admin.sock`, used by the desk CLI). This one
//! is open to the operator's UID, and every resident runs as the operator,
//! so every resident can connect. That is intended: residents build the
//! software this daemon installs. Nothing on this socket is authenticated,
//! and this module treats every byte read from it as attacker-influenced.
//! Bytes are hashed and validated by [`crate::bundle::validate_bundle`]
//! before anything durable happens to them. `request_id` is minted here from
//! an OS random source and never accepted from the wire. The
//! one-pending-stage invariant is enforced both by
//! [`crate::store::Store::record_stage`]'s on-disk check and by a mutex in
//! this module, which closes the check-then-write race between two
//! connections handled concurrently on one long-lived `Store` (see
//! [`Shared`]).
//!
//! A caller may also never finish. Every bound below (a per-I/O-call
//! timeout, a per-connection deadline, a cap on concurrent connections)
//! exists because otherwise a few sockets that never send anything could
//! block this daemon, the operator's only remote update channel,
//! indefinitely. See "Bounding a connection" below.
//!
//! ## The wire format
//!
//! This module defines the framing for `stage.sock`, and the repository
//! stager (`scripts/tunel-stage.sh`) and the resident's root client must
//! match it. One connection is one request:
//!
//! 1. A single newline-terminated JSON line, [`StageHeader`]:
//!    `{"verb":"stage"}`, `{"verb":"cancel","request_id":"…"}`, or
//!    `{"verb":"root","argv":[…],"cwd":"…"}`. The line is read under
//!    [`MAX_ROOT_HEADER_BYTES`], and a `stage` or `cancel` header longer than
//!    [`MAX_HEADER_BYTES`] is then refused, so a caller that never sends a
//!    newline cannot hold a worker waiting for one. The type has
//!    `#[serde(deny_unknown_fields)]`: an unknown field refuses the whole
//!    connection instead of being ignored, because a field ignored today
//!    would be acted on the day a later change gives it a meaning.
//!    `request_id` is used only by `cancel` (see [`handle_cancel`]). A
//!    `stage` header that carries one is parsed and the value ignored,
//!    because `do_stage` always mints its own.
//! 2. For `stage`: every byte that follows, up to end of stream (the caller
//!    shuts down its write half or closes after sending the bundle), is
//!    passed to [`crate::bundle::validate_bundle`]. This module does not
//!    parse tar itself. The same bytes are copied to a scratch file as they
//!    are read (see [`TeeToFile`]), so quarantine and hashing happen in one
//!    pass over the same bytes, as `crate::bundle::HashingReader`'s doc
//!    comment describes for the layer below. For `cancel` and `root`,
//!    nothing follows the header line.
//! 3. A single JSON response line ([`StageAck`], or `RootAck` for `root`),
//!    then the connection closes.
//!
//! ## What a stage does, and does not, prove
//!
//! A stage records **best-effort** provenance from `SO_PEERCRED`, read with
//! the same raw `libc` call as `crates/tunel-cp/src/launcher.rs`'s
//! `Peer::of`. It is duplicated rather than imported because this
//! root-owned crate does not depend on `tunel-cp` (see
//! `crates/tunel-updated/src/bundle.rs`'s module doc for the same rule about
//! `tar`). Unlike `Peer::of`'s callers in `tunel-cp`, nothing here calls
//! `verify_resident_peer` or anything like it. No unit's `MainPID` is
//! expected, because staging is not tied to one resident: any process with
//! the operator's UID may stage. The cgroup and peer uid are a hint for an
//! honest caller, labelled as one in every [`StagedMeta::provenance`] this
//! module writes, and never a credential. They are read once, immediately
//! after accept and before the header, because the pid `SO_PEERCRED` reports
//! can be reused by an unrelated process by the time a slow upload finishes.
//! Reading `/proc/<pid>/cgroup` later could describe whichever process then
//! holds that pid.
//!
//! ## This module's part of the `request_id` contract
//!
//! `crates/tunel-updated/src/store.rs`'s module doc states that the store's
//! at-most-one-pending check does not make a `request_id` single-use for
//! its whole lifetime: a store given the same id twice (staged, consumed,
//! staged again) accepts it both times. A phone's signature depends on the
//! id being **unguessable**, so that a captured or replayed
//! `deploy_response` cannot be applied to a bundle the operator was not
//! shown. [`mint_request_id`] provides that: 128 bits from
//! [`rand::rngs::OsRng`], hex encoded. It is the only source of a `stage`'s
//! `request_id`, because `do_stage` never reads one from the header even
//! when a caller sends it (see "The wire format"). No counter or timestamp
//! contributes to the value.
//!
//! ## Bounding a connection
//!
//! Without the four bounds below, four sockets that connected and sent
//! nothing occupied every thread of a small `spawn_blocking` pool, and an
//! unrelated `cancel` got no answer within five seconds (measured).
//! `spawn_blocking` tasks cannot be cancelled, so a blocked one never
//! returns its thread. With Tokio's production default of 512 blocking
//! threads, the same attack takes a hostile caller three lines of shell and
//! removes the operator's only remote update channel until a restart at the
//! desk.
//!
//! - **[`StageConfig::io_timeout`]**, set with `set_read_timeout` and
//!   `set_write_timeout` once the stream leaves nonblocking mode, bounds each
//!   blocking I/O call, so a connection that never sends a byte cannot hold
//!   its thread longer than that.
//! - **[`StageConfig::connection_deadline`]**, an absolute deadline checked
//!   in [`read_header`]'s loop and in [`TeeToFile::read`], bounds the whole
//!   connection, including a caller that sends one byte just inside
//!   `io_timeout` each time, which `io_timeout` alone does not stop.
//! - **[`StageConfig::max_concurrent_connections`]**, a
//!   [`tokio::sync::Semaphore`] acquired in the async [`handle_connection`]
//!   before the connection is passed to a blocking thread, so a caller
//!   opening many more connections than the cap waits at the async layer
//!   instead of using up the blocking pool. `connection_deadline` bounds the
//!   permit's read and upload phase (every `read_header` and
//!   `TeeToFile::read` call checks it) but **not** the commit after a
//!   successful upload. `Store::record_stage`'s file move (a cross-device
//!   copy plus three fsyncs when the scratch file and the store are on
//!   different filesystems, up to 512 MiB) runs with the permit held and has
//!   no deadline here. A permit is therefore held for at most
//!   `connection_deadline` up to a successful commit, plus the commit's own
//!   I/O time. The queue always drains, because nothing here holds a permit
//!   forever, but not necessarily within `connection_deadline`.
//! - **A startup sweep of stale scratch files**
//!   ([`sweep_stale_scratch_files`]). A connection that sent a complete
//!   valid bundle and then never closed its write half held a thread and a
//!   scratch file of up to [`crate::bundle::MAX_BUNDLE_BYTES`] (512 MiB) in
//!   `std::env::temp_dir()`, normally a tmpfs and so RAM, indefinitely.
//!   Nothing else in this module removes those scratch files. The other
//!   sweeps cover only `staged/`. The sweep removes only files older than
//!   [`SCRATCH_STALE_AGE`], which no connection still bound by
//!   `connection_deadline` can have written, so a file still being uploaded
//!   is never removed.
//!
//! `main.rs` runs [`serve_stage_with_config_and_gate`] with
//! [`StageConfig::default`]'s production values. `StageConfig` is a
//! parameter so a test can drive the real sweep task and the real
//! connection cap with short durations, for the same reason
//! [`sweep_expired_stage`] takes `now_ms` as a parameter.
//!
//! ## Expiry uses a monotonic clock once a stage is known
//!
//! [`StagedMeta::expires_at`] is a wall-clock value, which a phone shows as
//! a countdown. Re-deciding "has this expired?" against the wall clock for
//! fifteen minutes would let a backward NTP step keep a stage past its
//! window, and a forward step expire a card while the operator is
//! approving it. [`GateState::deadline`] holds a monotonic
//! [`std::time::Instant`] instead. It is set when a stage is recorded, or,
//! when this process starts with a stage already on disk, seeded once from
//! that stage's wall-clock `expires_at` on the first sweep. That seeding is
//! the only wall-clock read for this decision. Every later sweep compares
//! against the monotonic instant for as long as the process runs.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::io::AsRawFd as _;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use tokio::net::UnixListener;
use tokio::sync::Semaphore;

use base64::Engine as _;
use proto::frame::now_ms;
use proto::update::DeployTarget;

use crate::bundle::{self, BundleError};
use crate::root::{self, PeerSession, PendingRoot, RegisterError, RootAnswer, RootSlot};
use crate::store::{StagedMeta, Store};

/// How long a staged bundle stays pending before an expiry sweep clears it.
/// 15 minutes, the same window the approval broker gives an unanswered
/// approval.
pub const STAGE_EXPIRY_MS: u64 = 15 * 60 * 1000;

/// [`StageConfig::default`]'s sweep interval. It is far below the 15-minute
/// expiry, so an expired stage that has not been cleared blocks a new one
/// for at most 30 seconds.
const SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// [`StageConfig::default`]'s per-I/O-call timeout. See the module doc's
/// "Bounding a connection" section.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// [`StageConfig::default`]'s whole-connection deadline. See the module
/// doc's "Bounding a connection" section.
const CONNECTION_DEADLINE: Duration = Duration::from_secs(30);

/// [`StageConfig::default`]'s cap on connections handled at once.
///
/// The normal workload is one stager at a time, and a second slot lets a
/// `cancel` reach the daemon without waiting behind an upload. Each admitted
/// connection can hold a scratch file of up to
/// [`crate::bundle::MAX_BUNDLE_BYTES`] (512 MiB) in `std::env::temp_dir()`,
/// a tmpfs (RAM) in production, while it streams, and any resident can
/// connect. With a cap of four, measured against a real daemon, four
/// simultaneous uploads used up to 2 GiB of tmpfs at once. A cap of two
/// halves that worst case. The occupancy pre-check in [`do_stage`] is the
/// other half of the fix: it refuses a caller that cannot get the slot
/// before it streams any bytes.
const MAX_CONCURRENT_CONNECTIONS: usize = 2;

/// The cap on a `stage` or `cancel` header line. It fits a `cancel` naming a
/// 128-bit hex `request_id` many times over.
const MAX_HEADER_BYTES: u64 = 256;

/// The header cap for the `root` verb, whose header carries a whole argument
/// list. Every header line is read under this cap, and a `stage` or `cancel`
/// header longer than [`MAX_HEADER_BYTES`] is then refused.
pub const MAX_ROOT_HEADER_BYTES: u64 = 32 * 1024;

/// A scratch file older than this when [`serve_stage_with_config_and_gate`]
/// starts is a leftover from a previous run, not one a current connection is
/// writing: no connection can keep a scratch file open past
/// [`StageConfig::connection_deadline`], and this is ten times the default
/// deadline.
const SCRATCH_STALE_AGE: Duration = Duration::from_secs(300);

const SCRATCH_PREFIX: &str = "tunel-updated-stage-";
const SCRATCH_SUFFIX: &str = ".incoming";

/// The first line of a `stage.sock` connection (module doc, "The wire
/// format", which also says why `#[serde(deny_unknown_fields)]` is
/// required).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StageHeader {
    verb: String,
    /// Used by `cancel` only (see [`handle_cancel`]). It is a field of this one
    /// header type rather than of a separate `cancel` type, and
    /// `deny_unknown_fields` still refuses any field no verb expects.
    #[serde(default)]
    request_id: Option<String>,
    /// Used by `root` only: the command, exactly as it will run.
    #[serde(default)]
    argv: Option<Vec<String>>,
    /// Used by `root` only: the absolute folder it runs in.
    #[serde(default)]
    cwd: Option<String>,
}

/// The single response line for `stage` and `cancel`. A plain struct rather
/// than a tagged enum: this internal protocol has two operations, and each
/// field is either absent or the value the operation produced.
#[derive(Debug, Serialize, PartialEq)]
struct StageAck {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bundle_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    targets: Option<Vec<DeployTarget>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cleared: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl StageAck {
    fn staged(meta: &StagedMeta) -> Self {
        Self {
            ok: true,
            request_id: Some(meta.request_id.clone()),
            bundle_sha256: Some(meta.sha256.clone()),
            expires_at: Some(meta.expires_at),
            targets: Some(meta.targets.clone()),
            cleared: None,
            error: None,
        }
    }

    fn cancelled(cleared: bool) -> Self {
        Self {
            ok: true,
            request_id: None,
            bundle_sha256: None,
            expires_at: None,
            targets: None,
            cleared: Some(cleared),
            error: None,
        }
    }

    fn error(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            request_id: None,
            bundle_sha256: None,
            expires_at: None,
            targets: None,
            cleared: None,
            error: Some(msg.into()),
        }
    }
}

/// The timing and concurrency settings [`serve_stage_with_config_and_gate`]
/// runs with. [`Default`] gives the production values. A test uses much
/// shorter durations to drive the real sweep task and the real connection
/// cap. Every field is `pub`, as [`sweep_expired_stage`] is, because an
/// integration test cannot reach a crate-private item.
#[derive(Debug, Clone, Copy)]
pub struct StageConfig {
    pub sweep_interval: Duration,
    pub io_timeout: Duration,
    pub connection_deadline: Duration,
    pub max_concurrent_connections: usize,
    /// How long a newly recorded stage stays pending before the sweep clears it,
    /// in milliseconds. [`StageConfig::default`] uses [`STAGE_EXPIRY_MS`]. A test
    /// shortens it, with `sweep_interval`, to send a real stage through the real
    /// sweep task without waiting fifteen minutes.
    pub stage_expiry_ms: u64,
}

impl Default for StageConfig {
    fn default() -> Self {
        Self {
            sweep_interval: SWEEP_INTERVAL,
            io_timeout: IO_TIMEOUT,
            connection_deadline: CONNECTION_DEADLINE,
            max_concurrent_connections: MAX_CONCURRENT_CONNECTIONS,
            stage_expiry_ms: STAGE_EXPIRY_MS,
        }
    }
}

/// State shared by every connection [`serve_stage_with_config_and_gate`]
/// accepts: one `Store`, one gate around the calls that change it, and this
/// process's monotonic deadline for the pending stage, if any (module doc,
/// "Expiry uses a monotonic clock once a stage is known").
///
/// `Store::record_stage`'s occupancy check reads `staged/` and later writes
/// into it. Another process cannot interleave, because it would need the
/// store's `flock`. A second thread of this process using the same open
/// `Store`, which is what two concurrent connections on this listener are,
/// can. `gate` closes that window: every call that changes the store
/// (`record_stage`, `clear_pending`) runs with `gate` held, so "check
/// pending, then write" and "cancel" never interleave. Downloading, hashing
/// and validating a bundle, the slow part, run with `gate` free, so two
/// uploads do not block each other until one of them claims the slot.
///
/// `gate` orders `stage.sock` callers only. The separate `cross_socket_gate`
/// is shared with `card.sock`: cancel and expiry take it around
/// `clear_pending`, and the card handler holds it across verify, serial
/// minting, `consume_pending` and install. Without it, a cancel could remove
/// the stage metadata between the bundle's move and the metadata's removal,
/// and the consumed bundle would be reported as an internal error.
///
/// `gate` is locked with poisoning recovered
/// (`unwrap_or_else(|e| e.into_inner())`), never `.expect(..)`. The worst a
/// panic during an update can do to the guarded data is lose the in-memory
/// monotonic deadline, which the next sweep seeds again from the wall clock
/// once. A poisoned gate would instead make every later stage, cancel and
/// sweep fail in a daemon meant to run indefinitely.
struct Shared {
    store: Arc<Store>,
    gate: Mutex<GateState>,
    /// This server's expiry window in milliseconds (see
    /// [`StageConfig::stage_expiry_ms`]). `do_stage` reads it instead of
    /// [`STAGE_EXPIRY_MS`], so a server configured by a test uses its shorter
    /// window throughout.
    stage_expiry_ms: u64,
    /// The lock this module shares with `card.sock`'s `Shared::install_gate`.
    /// [`serve_stage_with_config_and_gate`]'s doc comment describes the
    /// corruption window it closes, and `crate::card`'s module doc ("The race
    /// between `consume_pending` and `stage.sock`'s `cancel`") describes the
    /// `card.sock` side. It is separate from [`Self::gate`], which orders this
    /// module's own callers (record, cancel, sweep), none of which waits on a
    /// `card.sock` caller. [`handle_cancel`] and [`sweep_due`] hold this lock
    /// only across their call to [`Store::clear_pending`], so that call never
    /// runs concurrently with `card.sock`'s `Store::consume_pending`.
    cross_socket_gate: Arc<std::sync::Mutex<()>>,
    /// The single root-request slot, shared with `card.sock`.
    root: Arc<RootSlot>,
}

/// The state [`Shared::gate`] protects: this process's monotonic deadline
/// for the pending stage, if it has one. `None` means either nothing is
/// pending or this process has not yet seeded a deadline for what is
/// pending. [`sweep_due`] tells the two apart by reading the store.
#[derive(Debug, Default)]
struct GateState {
    /// The `request_id` and monotonic deadline of the stage this process last
    /// recorded or found pending.
    deadline: Option<(String, Instant)>,
}

/// Serves `stage.sock`. [`StageConfig`] documents the timing and concurrency
/// settings.
///
/// This is the only entry point into the server, with no wrapper that
/// supplies a default config or a private gate. A wrapper that created its
/// own cross-socket gate would be a way for `main.rs` to stop sharing the
/// gate, which this comment explains below is required. Every caller passes
/// its gate explicitly: `main.rs` the shared `Arc`, and a test in
/// `tests/stage.rs` that needs a private one passes
/// `Arc::new(std::sync::Mutex::new(()))`.
///
/// **Why the lock must be shared with `card.sock`:**
/// `crate::store::Store::consume_pending` moves the quarantined bundle to
/// `installed/<serial>.bundle` before it removes the `.meta`. That order is
/// crash-safe, but it does not stop another caller in this process from
/// reading `staged/` between the two steps. [`handle_cancel`] and
/// [`sweep_due`] both call [`Store::clear_pending`], which lists `staged/`
/// and removes what it finds. If that runs after `consume_pending` has moved
/// the bundle and before it has removed the `.meta`, `clear_pending` removes
/// the `.meta`, and `consume_pending`'s final `fs::remove_file(&meta_path)`
/// fails with `NotFound`. `consume_pending` then returns `Err`, the phone is
/// told "an internal error", the minted serial is not reused, and
/// `installed/<serial>.bundle` stays on disk with no `Installed` log entry
/// and nothing that removes it (`Store::sweep_orphaned_bundles` reads only
/// `staged/`). That is a narrow but real corruption, unlike the transient
/// I/O failures `clear_pending`'s doc comment describes, which orphan
/// nothing.
///
/// [`handle_cancel`] and [`sweep_due`] therefore take `cross_socket_gate`
/// around their `clear_pending` call, and `card.rs`'s `run_response` holds
/// the same `Arc` (its `Shared::install_gate`) across the whole verify,
/// mint, consume and install sequence. A `cancel` or sweep tick during an
/// install waits until the whole sequence finishes before it starts
/// `clear_pending`. `main.rs` constructs the one `Arc<Mutex<()>>` and passes
/// it to both servers.
///
/// `root` is the single root-request slot. `main.rs` passes the same `Arc`
/// to `card.sock`'s server, which answers the cards this socket registers.
pub async fn serve_stage_with_config_and_gate(
    store: Arc<Store>,
    listener: UnixListener,
    config: StageConfig,
    cross_socket_gate: Arc<std::sync::Mutex<()>>,
    root: Arc<RootSlot>,
) {
    sweep_stale_scratch_files();

    // `store` is an `Arc` because `card.sock`'s server
    // (`crate::card::serve_card_with_config_and_gate`) answers
    // `deploy_response` against the same pending stage this module creates.
    // `gate` orders only this module's callers (see `Shared`), and
    // `cross_socket_gate` is the additional lock shared with `card.sock` (see
    // this function's doc comment).
    let shared = Arc::new(Shared {
        store,
        gate: Mutex::new(GateState::default()),
        stage_expiry_ms: config.stage_expiry_ms,
        cross_socket_gate,
        root,
    });
    let permits = Arc::new(Semaphore::new(config.max_concurrent_connections));

    let sweep_shared = Arc::clone(&shared);
    let sweep_interval = config.sweep_interval;
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(sweep_interval);
        loop {
            interval.tick().await;
            let shared = Arc::clone(&sweep_shared);
            let swept = tokio::task::spawn_blocking(move || {
                // Frees a root slot held for a unit found at startup once that unit has
                // ended.
                shared.root.sweep();
                sweep_due(&shared)
            })
            .await;
            match swept {
                Ok(Ok(true)) => tracing::info!("stage.sock: cleared an expired pending stage"),
                Ok(Ok(false)) => {}
                Ok(Err(err)) => tracing::warn!(error = %err, "stage.sock: expiry sweep failed"),
                Err(join_err) => {
                    tracing::warn!(error = %join_err, "stage.sock: expiry sweep task panicked")
                }
            }
        }
    });

    loop {
        let (stream, _addr) = match listener.accept().await {
            Ok(pair) => pair,
            Err(err) => {
                tracing::warn!(error = %err, "stage.sock: accept failed; stopping");
                return;
            }
        };
        let shared = Arc::clone(&shared);
        let permits = Arc::clone(&permits);
        let io_timeout = config.io_timeout;
        let connection_deadline = config.connection_deadline;
        tokio::spawn(async move {
            if let Err(err) =
                handle_connection(shared, permits, stream, io_timeout, connection_deadline).await
            {
                tracing::warn!(error = %err, "stage.sock: a connection ended with an error");
            }
        });
    }
}

/// Clears the pending stage if its `expires_at` is at or before `now_ms`.
/// Returns whether it cleared a stage.
///
/// This is a stateless wall-clock check, not what
/// [`serve_stage_with_config_and_gate`]'s background loop runs. The loop runs
/// [`sweep_due`], which uses a monotonic deadline once a stage is known
/// (module doc, "Expiry uses a monotonic clock once a stage is known"). This
/// function stays `pub` so a test, or another caller with an open `Store`,
/// can make a deterministic check without `Shared`'s monotonic state.
pub fn sweep_expired_stage(store: &Store, now_ms: u64) -> anyhow::Result<bool> {
    match store.pending() {
        Some(meta) if meta.expires_at <= now_ms => {
            store.clear_pending()?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// The expiry check [`serve_stage_with_config_and_gate`]'s background task
/// runs, with `gate` held so it cannot interleave with a `stage` commit or a
/// `cancel`. It compares against a monotonic deadline in `shared.gate`'s
/// [`GateState`] rather than the wall clock (module doc, "Expiry uses a
/// monotonic clock once a stage is known"). `now_ms()` is read only when
/// this process has no monotonic deadline for the pending stage (after a
/// restart that finds a stage on disk, or when the pending stage has
/// changed), and then only to seed the monotonic deadline once.
fn sweep_due(shared: &Shared) -> anyhow::Result<bool> {
    let mut state = shared.gate.lock().unwrap_or_else(|e| e.into_inner());
    let Some(meta) = shared.store.pending() else {
        state.deadline = None;
        return Ok(false);
    };
    let instant = match &state.deadline {
        Some((id, instant)) if *id == meta.request_id => *instant,
        _ => {
            let remaining = meta.expires_at.saturating_sub(now_ms());
            Instant::now() + Duration::from_millis(remaining)
        }
    };
    if Instant::now() < instant {
        state.deadline = Some((meta.request_id.clone(), instant));
        return Ok(false);
    }
    // Held around `clear_pending` only, not the whole function (see
    // `Shared::cross_socket_gate` for the race with `card.sock`'s
    // `consume_pending`).
    let _cross_guard = shared
        .cross_socket_gate
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let serial = shared.store.peek_next_serial().unwrap_or(0);
    shared.store.clear_pending()?;
    drop(_cross_guard);
    state.deadline = None;
    publish_withdrawn(shared, &meta.request_id, serial);
    Ok(true)
}

/// Tells every connected phone that the staged build `request_id` was
/// removed without being installed. Without this frame the card would stay
/// on a phone's screen indefinitely: the poll sends nothing when the state
/// becomes empty, and the tunnel's ring replays the last card on every
/// reconnect.
fn publish_withdrawn(shared: &Shared, request_id: &str, serial: u64) {
    shared
        .root
        .broadcast_frame(proto::update::UpdaterToTun::Result(
            proto::update::DeployResult {
                request_id: request_id.to_string(),
                serial,
                outcome: proto::update::DeployOutcome::Withdrawn,
                message: String::new(),
                candidate_build: None,
                reason: None,
                outstanding_rollback_failure: false,
            },
        ));
}

/// Moves one accepted `tokio` connection onto a blocking thread, where the
/// rest of this module runs: `bundle::validate_bundle` reads a
/// `std::io::Read`, and `SO_PEERCRED` is read with a raw `libc` call on a
/// file descriptor. Neither needs an async form for a socket with this
/// little traffic. `into_std` returns the stream in nonblocking mode, and
/// `set_nonblocking(false)` changes that before the blocking task reads,
/// because otherwise every read would fail with `WouldBlock`.
///
/// The semaphore permit is acquired before the conversion and held across
/// the whole `spawn_blocking` call. The module doc's "Bounding a connection"
/// section says why the permit is acquired at the async layer rather than
/// inside the blocking work it limits.
async fn handle_connection(
    shared: Arc<Shared>,
    permits: Arc<Semaphore>,
    stream: tokio::net::UnixStream,
    io_timeout: Duration,
    connection_deadline: Duration,
) -> anyhow::Result<()> {
    let permit = permits
        .acquire_owned()
        .await
        .expect("stage.sock's semaphore is never closed");
    let std_stream = stream.into_std()?;
    std_stream.set_nonblocking(false)?;
    tokio::task::spawn_blocking(move || {
        handle_connection_blocking(&shared, std_stream, io_timeout, connection_deadline, permit)
    })
    .await?
}

/// `permit` is held for the whole connection, except by a registered `root`
/// request, which releases it: that connection stays open until the phone
/// answers and must not block staging meanwhile.
fn handle_connection_blocking(
    shared: &Shared,
    stream: StdUnixStream,
    io_timeout: Duration,
    connection_deadline: Duration,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> anyhow::Result<()> {
    stream.set_read_timeout(Some(io_timeout))?;
    stream.set_write_timeout(Some(io_timeout))?;
    let deadline = Instant::now() + connection_deadline;
    // Read now, before the header or the body, because the peer's pid can be
    // reused later (module doc, "What a stage does, and does not, prove").
    let provenance = capture_provenance(&stream);

    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    let ack = match read_header(&mut reader, deadline) {
        Ok(header) if header.verb == "root" => {
            // The permit is released only for a request that was put on the phone.
            // A refused request keeps it through its answer and the drain below, so
            // refused connections held open never occupy more than
            // `max_concurrent_connections` blocking workers.
            let mut permit = Some(permit);
            let (answer, registered) = handle_root(shared, header, &writer, &mut permit);
            write_line(&mut writer, &answer)?;
            let _ = writer.shutdown(std::net::Shutdown::Write);
            if !registered {
                drain_to_deadline(&mut reader, deadline);
            }
            // A registered request's connection was held past its deadline without a
            // permit. It is closed now without draining.
            drop(permit);
            return Ok(());
        }
        Ok(header) => match header.verb.as_str() {
            "stage" => handle_stage(shared, &mut reader, provenance, deadline),
            "cancel" => handle_cancel(shared, header.request_id.as_deref()),
            other => StageAck::error(format!("unknown verb {other:?}; expected stage or cancel")),
        },
        Err(err) => StageAck::error(err.to_string()),
    };

    // Logged here, before the ack is written, so a refusal is recorded even
    // if the write fails. `handle_stage` returns a `StageAck` rather than an
    // `Err`, so the `tracing::warn!` around this function's caller in
    // `serve_stage_with_config_and_gate` runs only on I/O failures, never on
    // a refusal.
    if !ack.ok {
        tracing::warn!(
            error = ack.error.as_deref().unwrap_or("<no reason given>"),
            "stage.sock: refused a request"
        );
    }
    write_ack(&mut writer, &ack)?;

    // The ack is written, but the caller may still be uploading: a refusal
    // decided before the whole bundle arrived (an oversized or disallowed
    // entry, the pending-slot pre-check, any validation failure before end of
    // stream) has this shape, and the caller cannot tell the connection is
    // over. Dropping `writer` and `reader` here would race it: a `close`
    // while the kernel still holds unread input for this socket sends `RST`
    // instead of `FIN`, and an `RST` discards this process's unacknowledged
    // send buffer, so the ack just written may never arrive. Measured against
    // a real daemon with a real bundle containing an oversized entry: the
    // caller saw a connection reset and never the refusal reason. Shutting
    // down the write half first (a half-close, not a `close`) delivers what
    // was already sent. Draining what the caller still sends, bounded by the
    // same `deadline` as every other read on this connection, then lets the
    // caller's write finish or time out instead of failing.
    let _ = writer.shutdown(std::net::Shutdown::Write);
    drain_to_deadline(&mut reader, deadline);
    Ok(())
}

/// Reads and discards `reader` until end of stream or `deadline`. The call
/// site in [`handle_connection_blocking`] says why. Two bounds apply:
/// `deadline`, checked before each read, and the read timeout already set on
/// the stream, so a caller that stops sending mid-upload cannot hold the
/// connection open past it either.
fn drain_to_deadline(reader: &mut impl Read, deadline: Instant) {
    let mut buf = [0u8; 8192];
    loop {
        if Instant::now() >= deadline {
            return;
        }
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
    }
}

fn write_ack(writer: &mut impl Write, ack: &StageAck) -> anyhow::Result<()> {
    write_line(writer, ack)
}

fn write_line(writer: &mut impl Write, value: &impl Serialize) -> anyhow::Result<()> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    writer.write_all(line.as_bytes())?;
    writer.flush()?;
    Ok(())
}

/// Reads the header line under [`MAX_ROOT_HEADER_BYTES`] and `deadline`,
/// bounded with [`Read::take`] as `bundle::read_capped` bounds `meta.json`.
/// A caller that never sends a newline is refused, and the bytes buffered
/// are capped whatever the caller sends. A `stage` or `cancel` header longer
/// than [`MAX_HEADER_BYTES`] is refused after parsing. The line is collected
/// as a `Vec<u8>` and decoded as UTF-8 once complete. Converting each byte
/// to a `char` (`byte as char`, Latin-1) would corrupt every non-ASCII byte
/// and report the result as invalid JSON, which misstates the error.
fn read_header<R: BufRead>(reader: &mut R, deadline: Instant) -> anyhow::Result<StageHeader> {
    let mut limited = reader.take(MAX_ROOT_HEADER_BYTES + 1);
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if Instant::now() >= deadline {
            anyhow::bail!("connection exceeded its deadline while reading the header");
        }
        let n = limited.read(&mut byte)?;
        if n == 0 {
            anyhow::bail!("connection ended before a header line was sent");
        }
        if byte[0] == b'\n' {
            break;
        }
        line.push(byte[0]);
        if line.len() as u64 > MAX_ROOT_HEADER_BYTES {
            anyhow::bail!("header line exceeds {MAX_ROOT_HEADER_BYTES} bytes");
        }
    }
    let len = line.len() as u64;
    let text = String::from_utf8(line)
        .map_err(|e| anyhow::anyhow!("header line is not valid UTF-8: {e}"))?;
    let header: StageHeader = serde_json::from_str(text.trim())
        .map_err(|e| anyhow::anyhow!("header line is not valid JSON: {e}"))?;
    // Only `root` carries an argument list. The other verbs keep the smaller
    // cap.
    if header.verb != "root" && len > MAX_HEADER_BYTES {
        anyhow::bail!("header line exceeds {MAX_HEADER_BYTES} bytes");
    }
    Ok(header)
}

/// The single answer line a `root` connection is sent. Every answer carries
/// `outcome`. An older updater's error line has no `outcome`, which is how
/// the resident's client tells the two apart.
#[derive(Debug, Serialize)]
struct RootAck {
    ok: bool,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stdout_b64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stderr_b64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated: Option<bool>,
    /// On `ran`: whether the run's time limit stopped the command.
    #[serde(skip_serializing_if = "Option::is_none")]
    timed_out: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl RootAck {
    fn word(ok: bool, outcome: &'static str, error: Option<&str>) -> Self {
        Self {
            ok,
            outcome,
            exit_code: None,
            stdout_b64: None,
            stderr_b64: None,
            truncated: None,
            timed_out: None,
            error: error.map(str::to_string),
        }
    }

    fn refused(sentence: &str) -> Self {
        Self::word(false, "refused", Some(sentence))
    }

    fn answer(answer: RootAnswer) -> Self {
        let b64 = base64::engine::general_purpose::STANDARD;
        match answer {
            RootAnswer::Ran(out) => Self {
                ok: true,
                outcome: "ran",
                exit_code: out.exit_code,
                stdout_b64: Some(b64.encode(&out.stdout)),
                stderr_b64: Some(b64.encode(&out.stderr)),
                truncated: Some(out.truncated),
                timed_out: Some(out.timed_out),
                error: None,
            },
            RootAnswer::Refused(sentence) => Self::refused(&sentence),
            RootAnswer::Declined => Self::word(false, "declined", None),
            RootAnswer::Expired => Self::word(false, "expired", None),
            RootAnswer::Withdrawn => Self::word(false, "withdrawn", None),
        }
    }
}

/// A resident asks to run one command as root. The request is checked and
/// registered as the single root card on the phone, and the connection is
/// then held (outside the connection deadline, without its semaphore
/// permit) until the phone answers, the card expires, or the caller hangs
/// up.
///
/// `permit` is taken out of the `Option` and released only once the request
/// is registered.
/// Every refusal leaves it with the caller. The returned `bool` says whether
/// the request was registered.
fn handle_root(
    shared: &Shared,
    header: StageHeader,
    stream: &StdUnixStream,
    permit: &mut Option<tokio::sync::OwnedSemaphorePermit>,
) -> (RootAck, bool) {
    match register_root(shared, header, stream) {
        Ok(registration) => {
            drop(permit.take());
            (wait_for_root_answer(shared, stream, registration), true)
        }
        Err(refusal) => (refusal, false),
    }
}

/// Checks and registers a `root` request. A refusal is returned as the
/// answer line.
fn register_root(
    shared: &Shared,
    header: StageHeader,
    stream: &StdUnixStream,
) -> Result<root::Registration, RootAck> {
    let Some(model_id) = shared.root.config().session.model_id(stream) else {
        return Err(RootAck::refused(
            "Only a resident session can ask for root.",
        ));
    };
    let argv = header.argv.unwrap_or_default();
    let cwd = header.cwd.unwrap_or_default();
    if argv.is_empty() || !std::path::Path::new(&cwd).is_absolute() {
        return Err(RootAck::refused("The command or its folder is missing."));
    }
    let requested_at = now_ms();
    let record = PendingRoot {
        request_id: mint_request_id(),
        argv,
        cwd,
        model_id: Some(model_id),
        requested_at,
        expires_at: requested_at + shared.root.config().expiry_ms,
    };
    if !record.card().fits() {
        return Err(RootAck::refused(
            "The command is too long to show on the phone.",
        ));
    }
    let caller = match stream.try_clone() {
        Ok(caller) => caller,
        Err(err) => {
            tracing::warn!(error = %err, "stage.sock: could not hold a root request's connection");
            return Err(RootAck::refused(
                "This request could not be held. Try again.",
            ));
        }
    };
    shared
        .root
        .register(record, caller)
        .map_err(|err| match err {
            RegisterError::Busy => RootAck::word(
                false,
                "busy",
                Some("Another root request is waiting on the phone."),
            ),
            RegisterError::TooSoon => RootAck::word(
                false,
                "busy",
                Some("Too many root requests. Wait a moment and try again."),
            ),
        })
}

/// Waits for the phone's answer, checking the caller and the card's expiry
/// every [`root::LIVENESS_TICK`]. The read timeout is not used, because a
/// silent caller has not hung up.
fn wait_for_root_answer(
    shared: &Shared,
    stream: &StdUnixStream,
    registration: root::Registration,
) -> RootAck {
    let id = registration.request_id;
    loop {
        match registration.answers.recv_timeout(root::LIVENESS_TICK) {
            Ok(answer) => return RootAck::answer(answer),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return RootAck::answer(RootAnswer::Withdrawn);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // Both calls do nothing once the slot has moved on (a command running
                // for this request keeps running whatever the caller does). The answer
                // arrives on the channel.
                if Instant::now() >= registration.deadline {
                    shared.root.expire(&id);
                } else if root::hung_up(stream) {
                    shared.root.withdraw(&id);
                }
            }
        }
    }
}

fn handle_stage(
    shared: &Shared,
    reader: &mut impl Read,
    provenance: String,
    deadline: Instant,
) -> StageAck {
    match do_stage(shared, reader, provenance, deadline) {
        Ok(meta) => StageAck::staged(&meta),
        Err(err) => StageAck::error(err.to_string()),
    }
}

/// Streams the bundle body from `reader` into a root-owned scratch file,
/// hashing and validating it in the same pass, and commits it as the
/// pending stage only on success. The scratch file is removed on every path
/// that does not end in a successful commit, so a hostile or truncated
/// upload never leaves its bytes on disk and never takes the pending slot.
fn do_stage(
    shared: &Shared,
    reader: &mut impl Read,
    provenance: String,
    deadline: Instant,
) -> anyhow::Result<StagedMeta> {
    // An occupancy pre-check: if a stage is already pending, this attempt
    // cannot get the slot, and `Store::record_stage`'s own check after the
    // upload would refuse it anyway. Checking first refuses the caller before
    // it streams up to `bundle::MAX_BUNDLE_BYTES` (512 MiB) into a scratch
    // file. Measured against a real daemon without it: of six concurrent
    // stagers, five streamed in full before being refused "already pending".
    // The pre-check is advisory. A concurrent stage can commit between this
    // check and the gate-held check after the upload, and that later check
    // then refuses. The pre-check only makes that slower path rarer.
    if shared.store.pending().is_some() {
        anyhow::bail!("a stage is already pending; clear it before staging another");
    }

    let scratch_path = scratch_path()?;
    let scratch = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&scratch_path)?;
    let mut tee = TeeToFile {
        inner: reader,
        file: scratch,
        deadline,
    };

    let parsed = bundle::validate_bundle(&mut tee);
    // Whether or not the bundle validated, every byte read so far is in
    // `scratch_path`, or writing it there is what failed. The file is fsynced
    // before it is committed or deleted, so a crash right after a successful
    // validation cannot lose the bytes the manifest's hash describes.
    if let Err(err) = tee.file.sync_all() {
        let _ = fs::remove_file(&scratch_path);
        return Err(err.into());
    }
    drop(tee);

    let manifest = match parsed {
        Ok(m) => m,
        Err(err) => {
            let _ = fs::remove_file(&scratch_path);
            return Err(stage_refusal(err));
        }
    };

    let now = now_ms();
    let meta = StagedMeta {
        request_id: mint_request_id(),
        sha256: manifest.sha256().to_string(),
        targets: manifest.targets().to_vec(),
        staged_at: now,
        expires_at: now + shared.stage_expiry_ms,
        provenance,
        claimed_commit: manifest.claimed_commit().map(str::to_string),
        claimed_summary: manifest.claimed_summary().map(str::to_string),
    };

    let commit = {
        let mut state = shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        let result = shared.store.record_stage(meta.clone(), &scratch_path);
        if result.is_ok() {
            state.deadline = Some((
                meta.request_id.clone(),
                Instant::now() + Duration::from_millis(shared.stage_expiry_ms),
            ));
        }
        result
    };
    if let Err(err) = commit {
        let _ = fs::remove_file(&scratch_path);
        return Err(err);
    }
    Ok(meta)
}

/// The refusal a stager receives for a bundle that broke the format rules.
/// The `bundle refused:` prefix is the only difference from other failures
/// (an I/O error writing the scratch file, for example). No caller branches
/// on the kind, so one error type is enough.
fn stage_refusal(err: BundleError) -> anyhow::Error {
    anyhow::anyhow!("bundle refused: {err}")
}

/// Clears the pending stage only for a caller that names it. A `cancel` with
/// no `request_id`, or the wrong one, while a stage is pending is refused,
/// not treated as "clear whatever is there".
///
/// Measured end to end: a `cancel` without an id that cleared whatever was
/// pending let any caller on this open socket clear the stage the operator
/// was looking at on a card and stage different bytes under a new id
/// moments later. The stale card still could not install the new bytes,
/// because the signature covers `(request_id, bundle_sha256, serial)`. But
/// the card then matched nothing, and a loop of cancels kept an honest
/// stager's bundle from staying pending long enough to be shown at all.
/// Requiring the id prevents both: a caller can clear only a stage whose id
/// it was given (an honest stager receives it in its `stage` ack).
///
/// `cancel` with nothing pending does nothing, whatever `request_id` was
/// supplied, because there is no card to protect.
fn handle_cancel(shared: &Shared, request_id: Option<&str>) -> StageAck {
    let mut state = shared.gate.lock().unwrap_or_else(|e| e.into_inner());
    let Some(meta) = shared.store.pending() else {
        return StageAck::cancelled(false);
    };
    match request_id {
        Some(id) if id == meta.request_id => {
            // Held around `clear_pending` only (see `Shared::cross_socket_gate`).
            let _cross_guard = shared
                .cross_socket_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let serial = shared.store.peek_next_serial().unwrap_or(0);
            let result = shared.store.clear_pending();
            drop(_cross_guard);
            match result {
                Ok(()) => {
                    state.deadline = None;
                    publish_withdrawn(shared, &meta.request_id, serial);
                    StageAck::cancelled(true)
                }
                Err(err) => StageAck::error(err.to_string()),
            }
        }
        Some(_) => {
            StageAck::error("request_id does not name the pending stage; refusing to cancel it")
        }
        None => StageAck::error("a stage is pending; cancel must name its request_id"),
    }
}

/// Mints a `request_id`: 128 bits from the OS random source, hex encoded.
/// The module doc's section "This module's part of the `request_id`
/// contract" says why this is the only source of the value. It reads
/// `rand::rngs::OsRng` directly, as `crates/tunneld/src/registry.rs` does
/// for its tokens (`rand::rngs::OsRng.fill_bytes` then `hex::encode`),
/// rather than `rand::thread_rng()`, a userspace PRNG seeded from the OS
/// source, because the security of this value depends on its randomness and
/// the OS source is available directly.
fn mint_request_id() -> String {
    let mut raw = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    hex::encode(raw)
}

/// A path in the system temp directory, named with 128 random bits so two
/// concurrent stagers never share it. This follows
/// `crates/tunel-cp/src/bin/tunel-resident.rs`'s scratch files: the bytes
/// are kept out of `Store`'s private directory until the bundle has
/// validated. The caller opens the path with `create_new`, not `create`, so
/// the open fails if anything already exists at that name, including a
/// symlink an attacker placed there, instead of following or truncating it.
fn scratch_path() -> anyhow::Result<PathBuf> {
    let mut raw = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    Ok(std::env::temp_dir().join(format!(
        "{SCRATCH_PREFIX}{}{SCRATCH_SUFFIX}",
        hex::encode(raw)
    )))
}

/// Removes every `tunel-updated-stage-*.incoming` scratch file older than
/// [`SCRATCH_STALE_AGE`] from the system temp directory. Called once when
/// [`serve_stage_with_config_and_gate`] starts, never on a timer (module doc,
/// "Bounding a connection": nothing else removes these files). The age check
/// matters because a newer file can belong to a connection still being
/// served. That cannot happen at real startup, before any connection is
/// accepted, but tests call this function with several servers sharing one
/// temp directory. A file older than the limit predates anything
/// `connection_deadline` could still hold open.
///
/// Best-effort: a directory that cannot be listed, or an entry that cannot
/// be inspected or removed, is skipped, because the daemon must still
/// start.
pub fn sweep_stale_scratch_files() {
    let dir = std::env::temp_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !(name.starts_with(SCRATCH_PREFIX) && name.ends_with(SCRATCH_SUFFIX)) {
            continue;
        }
        let path = entry.path();
        let is_stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .and_then(|modified| {
                modified
                    .elapsed()
                    .map_err(|e| io::Error::other(e.to_string()))
            })
            .is_ok_and(|age| age >= SCRATCH_STALE_AGE);
        if !is_stale {
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => tracing::info!(
                path = %path.display(),
                "stage.sock: removed a stale scratch file left by a previous run"
            ),
            Err(err) => tracing::warn!(
                path = %path.display(),
                error = %err,
                "stage.sock: could not remove a stale scratch file at startup"
            ),
        }
    }
}

/// A [`Read`] wrapper that copies every byte it returns into `file`, so the
/// bytes are quarantined and hashed (`bundle::validate_bundle` reads through
/// this wrapper) in the same read. The sender cannot change the bytes
/// between hashing and quarantine, because both happen on one read. It also
/// checks `deadline` on every call (module doc, "Bounding a connection"):
/// `set_read_timeout` bounds one call, not the whole transfer, so a sender
/// sending one byte just inside that timeout each time would otherwise hold
/// this thread and this scratch file indefinitely.
struct TeeToFile<R> {
    inner: R,
    file: File,
    deadline: Instant,
}

impl<R: Read> Read for TeeToFile<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if Instant::now() >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "connection exceeded its deadline",
            ));
        }
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.file.write_all(&buf[..n])?;
        }
        Ok(n)
    }
}

/// The kernel-reported identity of `stream`'s peer. Each field is
/// best-effort and `None` when unknown, because a provenance hint that
/// cannot be read must not fail a valid stage.
struct PeerIdentity {
    pid: Option<i32>,
    uid: Option<u32>,
}

/// Reads `SO_PEERCRED` from `stream`. It returns a `PeerIdentity` on every
/// path and never an error, so a caller cannot treat a missing identity as a
/// reason to refuse the connection.
fn read_peer_identity(stream: &StdUnixStream) -> PeerIdentity {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `stream` owns the descriptor, which outlives this call. `cred`
    // is a `ucred` and `len` is exactly its size, as in
    // `crates/tunel-cp/src/launcher.rs`'s `Peer::of`, which this duplicates
    // rather than imports (see the module doc).
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::addr_of_mut!(cred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 || cred.pid <= 0 {
        return PeerIdentity {
            pid: None,
            uid: None,
        };
    }
    PeerIdentity {
        pid: Some(cred.pid),
        uid: Some(cred.uid),
    }
}

/// A best-effort, human-readable description of what staged this bundle:
/// the peer's cgroup (a resident unit or an interactive session) and its
/// uid. Any process with the operator's UID can connect, so the uid that
/// actually connected is worth showing even though nothing enforces it. It
/// is never authentication (module doc, "What a stage does, and does not,
/// prove").
fn capture_provenance(stream: &StdUnixStream) -> String {
    let identity = read_peer_identity(stream);
    let cgroup_desc = match identity.pid {
        Some(pid) => match fs::read_to_string(format!("/proc/{pid}/cgroup")) {
            Ok(cgroup) => classify_cgroup(&cgroup),
            Err(_) => format!("unknown (could not read pid {pid}'s cgroup)"),
        },
        None => "unknown (no peer pid reported)".to_string(),
    };
    let uid_desc = match identity.uid {
        Some(uid) => format!("peer uid {uid}"),
        None => "peer uid unknown".to_string(),
    };
    format!("{cgroup_desc}; {uid_desc}; best-effort, unauthenticated")
}

/// The resident a cgroup belongs to: `<id>` from a `resident-<id>.service`
/// path segment. A label for the card, not a security boundary.
pub fn resident_model_id(cgroup: &str) -> Option<String> {
    for line in cgroup.lines() {
        let path = line.rsplit_once(':').map_or(line, |(_, path)| path);
        for segment in path.split('/') {
            if let Some(id) = segment
                .strip_prefix("resident-")
                .and_then(|s| s.strip_suffix(".service"))
            {
                if !id.is_empty() {
                    return Some(id.to_string());
                }
            }
        }
    }
    None
}

/// Production's [`PeerSession`]: the connecting process's cgroup, read
/// through `SO_PEERCRED` and `/proc/<pid>/cgroup`.
pub struct CgroupPeerSession;

impl PeerSession for CgroupPeerSession {
    fn model_id(&self, stream: &StdUnixStream) -> Option<String> {
        let pid = read_peer_identity(stream).pid?;
        let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        resident_model_id(&cgroup)
    }
}

// Names the resident unit in `cgroup` text (the format of
// `/proc/<pid>/cgroup`, which `crates/tunel-cp/src/launcher.rs`'s
// `cgroup_names_unit` also reads), or reports an interactive session when
// no segment matches `resident-*.service`. `capture_provenance` adds the
// "best-effort, unauthenticated" caveat.
fn classify_cgroup(cgroup: &str) -> String {
    for line in cgroup.lines() {
        let path = line.rsplit_once(':').map_or(line, |(_, path)| path);
        for segment in path.split('/') {
            if let Some(rest) = segment
                .strip_prefix("resident-")
                .and_then(|s| s.strip_suffix(".service"))
            {
                return format!("resident unit resident-{rest}.service");
            }
        }
    }
    "interactive session (no resident-*.service in its cgroup)".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_cgroup_names_a_resident_unit() {
        let cgroup =
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/resident-abc123.service";
        let label = classify_cgroup(cgroup);
        assert!(
            label.contains("resident-abc123.service"),
            "expected the resident unit name in {label:?}"
        );
    }
    // Mutation: in `classify_cgroup`, change `strip_prefix("resident-")` to
    // `strip_prefix("nonexistent-")` so no segment matches. Run: this
    // fixture, which has a `resident-abc123.service` segment, falls through
    // to the "interactive session" branch, and the assertion above fails.

    #[test]
    fn classify_cgroup_reports_interactive_for_a_session_scope() {
        let cgroup = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/vte-spawn-1.scope";
        let label = classify_cgroup(cgroup);
        assert!(
            label.contains("interactive session"),
            "expected an interactive-session label for {label:?}"
        );
        assert!(
            !label.contains("resident unit"),
            "expected no resident unit named in {label:?}"
        );
    }
    // Mutation: in `classify_cgroup`, match any segment ending in `.service`
    // rather than only `resident-*.service` (for example
    // `segment.ends_with(".service")`). Run: this fixture's
    // `user@1000.service` segment matches, the function returns a "resident
    // unit" label naming `user@1000`, and both assertions above fail.

    #[test]
    fn mint_request_id_is_128_bits_of_lowercase_hex() {
        let id = mint_request_id();
        assert_eq!(
            id.len(),
            32,
            "128 bits hex-encoded is 32 characters: {id:?}"
        );
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
            "expected lowercase hex only: {id:?}"
        );
    }

    #[test]
    fn mint_request_id_does_not_repeat_across_many_calls() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..1000 {
            assert!(
                seen.insert(mint_request_id()),
                "mint_request_id produced the same value twice in 1000 calls"
            );
        }
    }
    // This test alone does not detect a predictable generator. A
    // monotonically increasing counter never repeats either: an `AtomicU64`
    // counter formatted as `format!("{:032x}", n)` has the same length and
    // character set, never repeats, and passed this test and every other test
    // in this crate. The test
    // `mint_request_id_output_is_not_distinguishable_from_a_counter_by_shape_alone`
    // below detects it.

    #[test]
    fn mint_request_id_output_is_not_distinguishable_from_a_counter_by_shape_alone() {
        // `mint_request_id_is_128_bits_of_lowercase_hex` and
        // `mint_request_id_does_not_repeat_across_many_calls` check shape:
        // length, alphabet, no repeats. A predictable generator can have the same
        // shape. A body replaced by a monotonically increasing `AtomicU64`
        // counter, hex-padded to 32 characters, passed the whole crate's suite
        // before this test was added. A counter, a millisecond timestamp, or any
        // other sequential id differs in distribution: consecutive outputs are
        // close in value and sorted. The replay defence depends on that
        // difference (`crates/tunel-updated/src/store.rs`'s module doc: the store
        // does not enforce single use of a `request_id`, so unpredictability is
        // the whole contract).
        //
        // Two deterministic checks on consecutive calls, the pattern `do_stage`
        // uses (one mint per stage attempt):
        const N: usize = 24;
        let ids: Vec<u128> = (0..N)
            .map(|_| {
                u128::from_str_radix(&mint_request_id(), 16)
                    .expect("32 lowercase hex characters parse as a u128")
            })
            .collect();

        // 1. Not monotonic in either direction. A counter, increasing or
        // decreasing, fails on every run. N independent random 128-bit values
        // come out sorted with probability 1/N!, about 10^-24 for N=24, so the
        // test does not flake in practice.
        let increasing = ids.windows(2).all(|w| w[0] < w[1]);
        let decreasing = ids.windows(2).all(|w| w[0] > w[1]);
        assert!(
            !increasing && !decreasing,
            "mint_request_id's output must not be monotonic across {N} consecutive calls              (increasing={increasing}, decreasing={decreasing}): {ids:x?}"
        );

        // 2. Not close together in value. A sequential generator (a counter, a
        // millisecond timestamp, a serial number) advances by a small amount per
        // call, and the counter above advances by exactly 1. For 128-bit values
        // drawn from `OsRng`, the largest of 23 consecutive gaps exceeds 2^32
        // with near certainty (a smaller gap has probability about
        // 2^32 / 2^128 per pair). A generator that never advances by more than a
        // few billion per call fails on every pair.
        let max_gap = ids
            .windows(2)
            .map(|w| w[1].abs_diff(w[0]))
            .max()
            .expect("N >= 2, so at least one gap exists");
        assert!(
            max_gap > (1u128 << 32),
            "expected at least one gap between consecutive ids to exceed 2^32, largest              observed was {max_gap} — a sequential generator (counter, timestamp, or similar)              never produces a gap this large: {ids:x?}"
        );
    }
    // Property: `mint_request_id`'s output is distributed like unpredictable
    // bits, not merely correctly shaped. The replay defence depends on this
    // (see the comments in the test above and the module doc's section "This
    // module's part of the `request_id` contract").
    // Mutation: replace `mint_request_id`'s body with
    // `format!("{:032x}", COUNTER.fetch_add(1, Ordering::Relaxed))` from a
    // `static COUNTER: AtomicU64`. Run: `ids` is strictly increasing
    // (`increasing = true`), so the first assertion fails. Every consecutive
    // gap is exactly `1`, so the second assertion (`max_gap > 2^32`) would
    // also fail on its own.

    struct NeverActive;
    impl crate::root::RootRunner for NeverActive {
        fn run(
            &self,
            _: &[String],
            _: &str,
            _: Duration,
        ) -> anyhow::Result<crate::root::RunOutput> {
            Ok(crate::root::RunOutput::default())
        }
        fn active(&self) -> bool {
            false
        }
    }

    /// Rule: the card's session is the `<id>` of a `resident-<id>.service`
    /// segment, and nothing else names one.
    ///
    /// Mutation: return the whole segment. Run: the first assertion fails.
    #[test]
    fn resident_model_id_reads_the_resident_unit() {
        let cgroup =
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/resident-abc123.service";
        assert_eq!(resident_model_id(cgroup).as_deref(), Some("abc123"));
        assert_eq!(
            resident_model_id(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/vte-spawn-1.scope"
            ),
            None
        );
        assert_eq!(
            resident_model_id("0::/system.slice/resident-.service"),
            None
        );
        assert_eq!(resident_model_id("0::/resident-x.service.d/y"), None);
    }

    fn temp_shared() -> (tempfile::TempDir, Shared) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store_arc = Arc::new(Store::open(dir.path()).expect("open store"));
        let shared = Shared {
            store: Arc::clone(&store_arc),
            gate: Mutex::new(GateState::default()),
            stage_expiry_ms: STAGE_EXPIRY_MS,
            cross_socket_gate: Arc::new(std::sync::Mutex::new(())),
            root: Arc::new(RootSlot::new(
                Arc::clone(&store_arc),
                Arc::new(NeverActive),
                crate::root::RootConfig::default(),
            )),
        };
        (dir, shared)
    }

    fn stage_meta(request_id: &str, expires_at: u64) -> StagedMeta {
        StagedMeta {
            request_id: request_id.to_string(),
            sha256: "a".repeat(64),
            targets: vec![],
            staged_at: 0,
            expires_at,
            provenance: String::new(),
            claimed_commit: None,
            claimed_summary: None,
        }
    }

    #[test]
    fn sweep_due_follows_the_monotonic_deadline_not_the_wall_clock_expires_at() {
        let (dir, shared) = temp_shared();
        let bytes_path = dir.path().join("incoming.bundle");
        fs::write(&bytes_path, b"bytes").unwrap();
        // By wall clock this stage expired long ago (`expires_at: 1`). If
        // `sweep_due` used the wall clock for its decision, it would clear it at
        // once.
        shared
            .store
            .record_stage(stage_meta("req-1", 1), &bytes_path)
            .unwrap();
        // A monotonic deadline an hour away, which `sweep_due` must follow.
        shared.gate.lock().unwrap().deadline = Some((
            "req-1".to_string(),
            Instant::now() + Duration::from_secs(3600),
        ));

        assert!(
            !sweep_due(&shared).unwrap(),
            "a monotonic deadline far in the future must not be cleared just because \
             `expires_at` (wall clock) says it is already overdue"
        );
        assert!(shared.store.pending().is_some());
    }

    // Property: an expiry is announced like a cancel. Mutation: drop the
    // `publish_withdrawn` call in `sweep_due`.
    #[test]
    fn sweep_due_announces_the_withdrawal_of_an_expired_stage() {
        let (dir, shared) = temp_shared();
        let bytes_path = dir.path().join("incoming.bundle");
        fs::write(&bytes_path, b"bytes").unwrap();
        shared
            .store
            .record_stage(stage_meta("req-w", 1), &bytes_path)
            .unwrap();
        let mut rx = shared.root.subscribe();
        assert!(sweep_due(&shared).unwrap());
        match rx.try_recv() {
            Ok(proto::update::UpdaterToTun::Result(r)) => {
                assert_eq!(r.request_id, "req-w");
                assert_eq!(r.outcome, proto::update::DeployOutcome::Withdrawn);
            }
            other => panic!("expected a withdrawn result, got {other:?}"),
        }
    }

    // Property: once a monotonic deadline is recorded, `sweep_due` decides
    // from it, not from `StagedMeta::expires_at`. Mutation: in `sweep_due`,
    // drop the `Some((id, instant)) if *id == meta.request_id => *instant`
    // arm and always compute `instant` from `meta.expires_at` (a wall-clock
    // comparison on every tick). Run: this fixture's `expires_at: 1` is long
    // past, so the mutated code clears it at once and
    // `shared.store.pending().is_some()` fails.

    #[test]
    fn sweep_due_seeds_a_missing_monotonic_deadline_from_the_wall_clock_once() {
        let (dir, shared) = temp_shared();
        let bytes_path = dir.path().join("incoming.bundle");
        fs::write(&bytes_path, b"bytes").unwrap();
        // Not expired by wall clock (an hour away), and this process has no
        // monotonic deadline for it, as after a daemon restart that finds a
        // stage on disk.
        shared
            .store
            .record_stage(stage_meta("req-2", now_ms() + 3_600_000), &bytes_path)
            .unwrap();

        assert!(
            !sweep_due(&shared).unwrap(),
            "a stage not yet expired by wall clock, discovered with no monotonic record, must \
             be seeded rather than cleared"
        );
        assert!(shared.store.pending().is_some());
        assert!(
            shared.gate.lock().unwrap().deadline.is_some(),
            "a monotonic deadline must now be recorded for it"
        );
    }
    // Property: a stage found pending with no monotonic deadline (after a
    // restart) is seeded, neither cleared at once nor left unswept. Mutation:
    // in `sweep_due`, make the fallback arm treat a missing or mismatched
    // record as already due (`Instant::now()`) instead of seeding from
    // `meta.expires_at`. Run: this fixture's unexpired stage is cleared on
    // the first sweep, and the second assertion fails.

    #[test]
    fn sweep_due_clears_once_the_monotonic_deadline_has_passed() {
        let (dir, shared) = temp_shared();
        let bytes_path = dir.path().join("incoming.bundle");
        fs::write(&bytes_path, b"bytes").unwrap();
        shared
            .store
            .record_stage(stage_meta("req-3", now_ms() + 3_600_000), &bytes_path)
            .unwrap();
        shared.gate.lock().unwrap().deadline =
            Some(("req-3".to_string(), Instant::now() - Duration::from_secs(1)));

        assert!(
            sweep_due(&shared).unwrap(),
            "a monotonic deadline already in the past must be cleared even though wall-clock \
             `expires_at` says it is an hour out"
        );
        assert!(shared.store.pending().is_none());
    }
}
