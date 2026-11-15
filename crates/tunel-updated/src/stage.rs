//! `stage.sock` — the one door a resident is allowed to knock on.
//!
//! Every other socket this daemon owns speaks to something that already
//! authenticates itself (`tunneld`, on `card.sock`) or to the desk (the
//! `trust`/`list` CLI). This one is deliberately open to the operator's own
//! UID, which — a resident is not sandboxed from the
//! operator — means it is open to every resident, because residents are
//! what build the software this daemon installs. Nothing on this socket is
//! authenticated. Everything read from it is attacker-influenced input, and
//! this module treats it that way: bytes are hashed and validated by
//! [`crate::bundle::validate_bundle`] before anything durable happens to
//! them, `request_id` is minted here from an OS random source and never
//! accepted from the wire, and the one-pending-stage invariant is enforced
//! both by [`crate::store::Store::record_stage`]'s own on-disk check and by
//! a mutex in this module that closes the TOCTOU window a shared, long-lived
//! `Store` opens between two connections handled concurrently in this same
//! process (see [`Shared`]).
//!
//! Being open to any caller also means being open to a caller that never
//! means to finish: nothing here trusts a connection to behave, and every
//! bound below (a per-I/O-call timeout, a per-connection deadline, a cap on
//! concurrent connections) exists because this daemon — the operator's
//! only remote update channel — could otherwise be wedged indefinitely by
//! a handful of sockets that simply never send anything. See "Bounding a
//! connection" below.
//!
//! ## The wire shape
//!
//! Nothing upstream of this module specifies a framing for `stage.sock`, so
//! this is where it is decided — the repository stager
//! (`scripts/tunel-stage.sh`) is the consumer and must match it. One
//! connection is one request:
//!
//! 1. A single newline-terminated JSON line, [`StageHeader`]: `{"verb":
//!    "stage"}`, or `{"verb":"cancel","request_id":"…"}`. Capped at
//!    [`MAX_HEADER_BYTES`] so a caller that never sends a newline cannot
//!    hold a worker forever waiting for one, and closed with `#[serde(
//!    deny_unknown_fields)]` — an unrecognised field refuses the whole
//!    connection rather than being silently ignored, which matters because
//!    a field silently ignored today is a field silently *honoured* the day
//!    a later change gives it meaning. `request_id` is meaningful only for
//!    `cancel` (see [`handle_cancel`]); a `stage` request that includes one
//!    anyway has it parsed and then ignored — `do_stage` always mints its
//!    own, never reads the header's.
//! 2. For `stage`: every byte that follows, to end of stream (the caller
//!    shuts down its write half or closes once the bundle is sent), is fed
//!    straight through to [`crate::bundle::validate_bundle`] — this module
//!    does not parse tar itself. The same bytes are teed to a scratch file
//!    as they are read (see [`TeeToFile`]), so quarantine and hashing happen
//!    in the same pass over the same bytes, the way [`crate::bundle::
//!    HashingReader`]'s own doc comment describes for the layer below this
//!    one. For `cancel`: nothing follows the header line.
//! 3. A single JSON response line, [`StageAck`], then the connection closes.
//!
//! ## What a stage does, and does not, prove
//!
//! A stage records **best-effort** provenance from `SO_PEERCRED` — read with
//! the same raw `libc` pattern `crates/tunel-cp/src/launcher.rs`'s `Peer::of`
//! uses, reimplemented here rather than imported because this crate is
//! root-owned and deliberately does not depend on `tunel-cp` (see `crates/
//! tunel-updated/src/bundle.rs`'s module doc for the same rule stated about
//! `tar`). Unlike `Peer::of`'s callers in `tunel-cp`, nothing here calls
//! `verify_resident_peer` or anything like it: there is no unit whose
//! `MainPID` a stager is expected to be, because staging is not scoped to
//! one resident's identity at all — any process running as the operator's
//! UID may stage. The cgroup (and peer uid) read is a hint for the honest
//! case, labelled as one on every [`StagedMeta::provenance`] this module
//! writes, never a credential a caller must present. It is captured once,
//! immediately after accept — before the header is even read, let alone the
//! bundle body — because the pid `SO_PEERCRED` names can be reused by an
//! unrelated process by the time a slow upload finishes; reading `/proc/
//! <pid>/cgroup` late would risk describing whoever now holds that pid, not
//! whoever actually connected.
//!
//! ## What this module owns of the `request_id` contract
//!
//! `crates/tunel-updated/src/store.rs`'s module doc states plainly that the
//! store's at-most-one-pending check is not what makes a `request_id`
//! single-use across its whole lifetime — a store handed the same id twice,
//! staged and consumed and staged again, will accept it both times. What a
//! phone's signature actually depends on is that the id is **unguessable**,
//! so a captured or replayed `deploy_response` cannot be walked onto a
//! bundle nobody showed the operator. [`mint_request_id`] is the whole of
//! that: 128 bits from [`rand::rngs::OsRng`], hex encoded, and —
//! structurally, not by convention — the only place a `request_id` value can
//! originate for a `stage`, because `do_stage` never reads one from the
//! header even when a caller sends it (see the wire-shape section above).
//! There is no counter and no timestamp anywhere near this value.
//!
//! ## Bounding a connection
//!
//! Four separate bounds, none of which was here in this module's first
//! draft, and all four measured missing by the same review: four sockets
//! that connected and sent nothing occupied every thread in a small
//! `spawn_blocking` pool, and an ordinary `cancel` — nothing to do with
//! those four connections at all — got no answer within five seconds.
//! `spawn_blocking` tasks are not cancellable, so a wedged one never returns
//! the thread; with Tokio's production default of 512 blocking threads, the
//! same shape of attack costs a hostile caller three lines of shell and
//! costs the operator their only remote update channel, recoverable only by
//! a restart at the desk.
//!
//! - **[`StageConfig::io_timeout`]**, applied via `set_read_timeout` /
//!   `set_write_timeout` right after the stream leaves nonblocking mode —
//!   bounds any single blocking I/O call, so a connection that never sends
//!   a byte cannot hold its thread past this.
//! - **[`StageConfig::connection_deadline`]**, an absolute deadline checked
//!   inside [`read_header`]'s own loop and inside [`TeeToFile::read`] —
//!   bounds the *whole* connection even against a caller that trickles one
//!   byte just under `io_timeout` at a time forever, which `io_timeout`
//!   alone cannot catch.
//! - **[`StageConfig::max_concurrent_connections`]**, a [`tokio::sync::
//!   Semaphore`] acquired in the async [`handle_connection`] *before* the
//!   connection is ever handed to a blocking thread — so a caller opening
//!   far more connections than the cap queues cheaply at the async layer
//!   instead of exhausting the blocking pool one thread at a time.
//!   `connection_deadline` bounds the permit's read/upload phase — every
//!   `read_header` call and every `TeeToFile::read` call checks it — but
//!   **not** the commit that follows a successful upload: `Store::
//!   record_stage`'s own file move (a cross-device copy plus three fsyncs
//!   when the scratch file and the store are on different filesystems, up
//!   to the same 512 MiB) runs with the permit still held and answers to no
//!   deadline of this module's. A permit is therefore bounded by
//!   `connection_deadline` for everything up to a successful commit, and
//!   by however long that commit's own I/O takes beyond it — the queue
//!   still always drains (nothing here can hold a permit forever), just not
//!   provably within `connection_deadline` alone.
//! - **A startup sweep of stale scratch files** ([`sweep_stale_scratch_files`]),
//!   because the same bug had a second, quieter half: a connection that
//!   sends a complete valid bundle and then never closes its write half
//!   held a thread *and* a scratch file — up to [`crate::bundle::
//!   MAX_BUNDLE_BYTES`] (512 MiB) in `std::env::temp_dir()`, normally
//!   tmpfs, i.e. RAM — indefinitely; nothing else in this module ever swept
//!   `staged/`'s scratch siblings, only `staged/` itself. Age-gated (see
//!   [`SCRATCH_STALE_AGE`]) so it only ever removes a file old enough that
//!   no connection still bound by `connection_deadline` could have written
//!   it, never a scratch file genuinely mid-upload.
//!
//! [`serve_stage_with_config_and_gate`] with [`StageConfig::default`]'s
//! production values is the shape `main.rs` runs; `StageConfig` is exposed
//! as its own parameter so a test can drive the real spawned sweep task and
//! the real connection cap without waiting on
//! production-scale durations, the same reason [`sweep_expired_stage`] takes
//! `now_ms` as a parameter rather than reading the clock itself.
//!
//! ## The expiry clock is monotonic, not wall clock, once a stage is known
//!
//! [`StagedMeta::expires_at`] is a wall-clock value — it is what a phone
//! displays as a countdown, and wall clocks are the right thing to show a
//! human. They are the wrong thing for *this process* to keep re-deciding
//! "has this expired?" against for fifteen minutes at a time: a backward NTP
//! step would park a stage past its window, and a forward step would expire
//! a card out from under a tap in progress — in the one daemon whose whole
//! job is keeping the machine's software trustworthy. [`GateState::deadline`]
//! holds a monotonic [`std::time::Instant`] instead, set once when a stage is
//! recorded (or, on the first sweep after this process starts with a stage
//! already on disk from a previous run, seeded once from that stage's
//! wall-clock `expires_at` — the one place this module still reads wall
//! clock for this decision, and only when no monotonic reference yet
//! exists). Every sweep after that compares against the monotonic instant,
//! never against wall clock again, for as long as this process runs.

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

/// How long a staged bundle stays pending before an expiry sweep clears it,
/// matching the approval broker's own window of 15 minutes for an unanswered
/// approval.
pub const STAGE_EXPIRY_MS: u64 = 15 * 60 * 1000;

/// [`StageConfig::default`]'s sweep interval. Well under the 15-minute
/// expiry itself, so the window during which an expired-but-uncleared stage
/// blocks a fresh one is small without polling so often it costs anything
/// measurable.
const SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// [`StageConfig::default`]'s per-I/O-call timeout. See the module doc's
/// "Bounding a connection" section.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// [`StageConfig::default`]'s whole-connection deadline. See the module
/// doc's "Bounding a connection" section.
const CONNECTION_DEADLINE: Duration = Duration::from_secs(30);

/// [`StageConfig::default`]'s cap on connections handled at once.
///
/// Two, not the original four: the honest workload is exactly one stager
/// at a time, and a second slot is enough headroom for a `cancel` to reach
/// the daemon without waiting behind a whole upload — a stager that is
/// actually staging never needs a third. Measured against a real daemon
/// with the original value of four: `MAX_CONCURRENT_CONNECTIONS` bounds
/// blocking-pool exhaustion correctly, but each connection admitted before
/// its own upload is refused can independently hold a scratch file up to
/// [`crate::bundle::MAX_BUNDLE_BYTES`] (512 MiB) in `std::env::temp_dir()`
/// — tmpfs in production, i.e. RAM — for as long as it is streaming; four
/// concurrent stagers therefore cost up to four times that (measured: four
/// simultaneous 512 MiB-capable uploads, up to 2 GiB of tmpfs at once), open
/// to any resident by this socket's own design. Halving the cap halves that
/// worst case; the occupancy pre-check in [`do_stage`] (below) is the other
/// half of the same fix — it refuses a caller that cannot possibly win the
/// slot before it ever streams a byte, rather than only after.
const MAX_CONCURRENT_CONNECTIONS: usize = 2;

/// The header line's own cap. Wide enough for a `cancel` naming a 128-bit
/// hex `request_id` many times over; a caller sending more than this before
/// a newline is refused rather than read indefinitely.
const MAX_HEADER_BYTES: u64 = 256;

/// The header cap for the `root` verb, whose header carries a whole argument
/// list. The line is read under this cap; a `stage` or `cancel` header longer
/// than [`MAX_HEADER_BYTES`] is then refused as before.
pub const MAX_ROOT_HEADER_BYTES: u64 = 32 * 1024;

/// A scratch file older than this at [`serve_stage_with_config_and_gate`] startup is
/// certainly a leftover from a previous run, never a connection this
/// process itself is still serving — no connection this process ever
/// accepts can hold a scratch file open past [`StageConfig::
/// connection_deadline`], and this is many times that.
const SCRATCH_STALE_AGE: Duration = Duration::from_secs(300);

const SCRATCH_PREFIX: &str = "tunel-updated-stage-";
const SCRATCH_SUFFIX: &str = ".incoming";

// ------------------------------------------------------------- wire types

/// The first line of a `stage.sock` connection. See the module doc's "wire
/// shape" section. `#[serde(deny_unknown_fields)]` is load-bearing: see the
/// same section for why a silently-ignored field is worse than a refused
/// connection.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StageHeader {
    verb: String,
    /// Meaningful for `cancel` only — see [`handle_cancel`]. Present on
    /// `StageHeader` (rather than a second, cancel-only type) because one
    /// small header type for the whole socket is simpler than two, and
    /// `deny_unknown_fields` still refuses anything neither verb expects.
    #[serde(default)]
    request_id: Option<String>,
    /// Meaningful for `root` only: the command, exactly as it will run.
    #[serde(default)]
    argv: Option<Vec<String>>,
    /// Meaningful for `root` only: the absolute folder it runs in.
    #[serde(default)]
    cwd: Option<String>,
}

/// The single response line this module ever writes back. Plain and
/// non-generic rather than a tagged enum: an internal protocol with exactly
/// two operations does not need the ceremony `proto::update`'s phone-facing
/// types carry, and every field here is either absent or exactly what the
/// operation produced.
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

// ---------------------------------------------------------------- serving

/// The timing and concurrency knobs [`serve_stage_with_config_and_gate`] runs under.
/// [`Default`] gives the production values; a test builds one with much
/// shorter durations to drive the real spawned sweep task and the real
/// connection cap without production-scale waits. Not part of the interface
/// the brief names; every field is `pub` for the same reason [`sweep_expired_stage`]
/// is, since an integration test cannot reach a crate-private item.
#[derive(Debug, Clone, Copy)]
pub struct StageConfig {
    pub sweep_interval: Duration,
    pub io_timeout: Duration,
    pub connection_deadline: Duration,
    pub max_concurrent_connections: usize,
    /// How long a newly recorded stage stays pending before it is due for
    /// the sweep, in milliseconds. [`StageConfig::default`] is
    /// [`STAGE_EXPIRY_MS`]; a test shrinks this (alongside `sweep_interval`)
    /// to drive a real stage through the real spawned sweep task without
    /// waiting fifteen minutes.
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

/// Every connection handled by [`serve_stage_with_config_and_gate`] shares one
/// `Store` and one gate around the calls that mutate it, plus this
/// process's own monotonic view of when the pending stage (if any) is
/// actually due — see the module doc's closing section.
///
/// `Store::record_stage`'s own occupancy check is a read of `staged/`
/// followed later by a write into it — safe against a second *process*
/// racing it, because that process would need this store's `flock`, but
/// **not** safe against a second call from a different thread of this same
/// process holding the same open `Store`, which is exactly what two
/// concurrent connections on this listener are. `gate` closes that window:
/// every call that mutates the store (`record_stage`, `clear_pending`) runs
/// with `gate` held, so "check pending, then write" and "cancel" can never
/// interleave with each other, however many connections are in flight.
/// Downloading, hashing and validating a bundle — the slow part — happens
/// with `gate` free, so two stagers uploading at once do not block each
/// other's transfer, only the instant where one of them would actually
/// claim the slot.
///
/// `Self::gate` closes races among `stage.sock` callers only. The separate
/// `cross_socket_gate` is shared with `card.sock`: cancel and expiry take it
/// around `clear_pending`, while the card handler holds it across verify,
/// serial minting, `consume_pending`, and install. Without that second gate a
/// cancel could remove the stage metadata between the bundle relocation and
/// metadata cleanup, leaving a consumed bundle reported as an internal error.
///
/// `gate` is locked with [`std::sync::Mutex::lock`]'s poisoning recovered
/// from (`unwrap_or_else(|e| e.into_inner())`), never `.expect(..)`: the
/// data it guards is a plain on-disk-mirroring record with no invariant that
/// a panic mid-update could leave *worse* than losing the in-memory
/// monotonic deadline (which just re-seeds from wall clock, once, on the
/// next sweep) — a poisoned, permanently unusable gate would instead be a
/// single panic away from killing every future stage, cancel and sweep in a
/// daemon meant to run indefinitely, which costs far more than the poisoning
/// protects.
struct Shared {
    store: Arc<Store>,
    gate: Mutex<GateState>,
    /// This server's configured expiry window, in milliseconds — see
    /// [`StageConfig::stage_expiry_ms`]. Read by `do_stage` instead of the
    /// [`STAGE_EXPIRY_MS`] constant directly, so a test-configured server
    /// actually uses its own shorter window end to end.
    stage_expiry_ms: u64,
    /// The cross-socket lock this module shares with `card.sock`'s own
    /// `Shared::install_gate` — see [`serve_stage_with_config_and_gate`]'s
    /// doc comment for the corruption window this closes, and `crate::
    /// card`'s own module doc ("Closing the race between `consume_pending`
    /// and `stage.sock`'s `cancel`") for the matching half.
    /// **Distinct from [`Self::gate`] above**: `gate` serializes this
    /// module's own callers against each other (record_stage/cancel/sweep,
    /// none of which ever needs to wait on a `card.sock` caller); this field
    /// is the one and only thing [`handle_cancel`] and [`sweep_due`] hold
    /// across their own call to [`Store::clear_pending`], so that call can
    /// never run concurrently with `card.sock`'s `Store::consume_pending`.
    cross_socket_gate: Arc<std::sync::Mutex<()>>,
    /// The one root request slot, shared with `card.sock`.
    root: Arc<RootSlot>,
}

/// The state [`Shared::gate`] actually protects: this process's own
/// monotonic view of the pending stage's deadline, if it has one. `None`
/// means either nothing is pending or this process has not yet observed
/// (and seeded a deadline for) whatever is pending — [`sweep_due`] tells the
/// two apart by asking the store.
#[derive(Debug, Default)]
struct GateState {
    /// The request_id and monotonic instant of whatever stage this process
    /// itself last recorded or observed as pending.
    deadline: Option<(String, Instant)>,
}

/// [`StageConfig`]'s own doc comment covers the timing and concurrency
/// knobs this exposes.
///
/// **The only entry point into this server — no config-defaults or
/// private-gate convenience wrappers exist beside it.** An earlier version
/// had `serve_stage`/`serve_stage_with_config` siblings that minted their
/// own private, unshared cross-socket gate; each was a route `main.rs`
/// could have been rewired through by mistake, silently un-sharing the
/// gate this function's own doc comment (below) explains is load-bearing —
/// the same posture `crate::store::Store`'s own module doc records for why
/// `retain_installed` was made private rather than merely documented
/// against, taken one step further here since a `pub(crate)` version would
/// still have been unreachable from `main.rs` (a separate crate) while
/// remaining dead code inside this one. Every caller, production and test
/// alike, now names its own gate explicitly: `main.rs` its one real shared
/// `Arc`, and each test in `tests/stage.rs` that needs a private one
/// constructs `Arc::new(std::sync::Mutex::new(()))` itself.
///
/// **Why a lock shared with `card.sock` is required, not merely a good
/// idea:** `crate::store::Store::consume_pending`'s own doc comment states
/// its crash-safety precisely — the quarantined bundle is moved to
/// `installed/<serial>.bundle` *before* its `.meta` is removed — but says
/// nothing about a *concurrent caller in this same process* reading
/// `staged/` in between those two steps. [`handle_cancel`] and [`sweep_due`]
/// both call [`Store::clear_pending`], which lists whatever is currently in
/// `staged/` and removes it; if that runs in the exact window after
/// `consume_pending` has moved the bundle out but before it has removed the
/// `.meta`, `clear_pending` sees and removes the now-orphaned `.meta` itself,
/// and `consume_pending`'s own trailing `fs::remove_file(&meta_path)` then
/// fails with `NotFound` — `consume_pending` returns `Err`, the phone is told
/// "an internal error", the serial that was already minted is never freed for
/// reuse, and `installed/<serial>.bundle` is left on disk with no `Installed`
/// log entry and nothing that ever sweeps it (`Store::sweep_orphaned_bundles`
/// only looks at `staged/`). This is a real, if narrow, corruption path —
/// not merely the
/// "robustness gap, not corruption" `clear_pending`'s own transient-I/O-error
/// framing describes for the ordinary case where nothing gets orphaned.
///
/// The shared gate is the cross-server fix: [`handle_cancel`] and
/// [`sweep_due`] acquire `cross_socket_gate` around
/// their own `clear_pending` call, and `card.rs`'s `run_response` holds the
/// *same* `Arc` (as its `Shared::install_gate`) around its whole
/// verify -> mint -> consume -> install sequence — so a `cancel` or a sweep
/// tick arriving at any point during an in-flight install now waits for the
/// whole sequence to finish (not just the narrow internal window) before it
/// can even begin `clear_pending`. `main.rs` is what constructs one
/// `Arc<Mutex<()>>` and hands it to both servers; see its own doc comment.
///
/// `root` is the one root-request slot; `main.rs` hands the same `Arc` to
/// `card.sock`'s server, which answers the cards this socket registers.
pub async fn serve_stage_with_config_and_gate(
    store: Arc<Store>,
    listener: UnixListener,
    config: StageConfig,
    cross_socket_gate: Arc<std::sync::Mutex<()>>,
    root: Arc<RootSlot>,
) {
    sweep_stale_scratch_files();

    // `store` is an `Arc` because it is shared with `card.sock`'s own
    // server (`crate::card::serve_card_with_config_and_gate`, a sibling consumer that answers a
    // `deploy_response` against the same pending stage this module
    // creates) — this module never assumes it is the only holder. `gate`
    // only ever needs to serialize this module's own callers against each
    // other; see `Shared`'s doc comment. `cross_socket_gate` is the
    // narrower, additional lock shared with that sibling — see this
    // function's own doc comment.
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
                // A root slot held for a unit found at startup is freed here
                // once that unit has ended.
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

/// Clears the pending stage if it exists and its `expires_at` is at or
/// before `now_ms`. Returns whether it actually cleared something.
///
/// A pure, stateless, wall-clock function — not what [`serve_stage_with_config_and_gate`]'s
/// own background loop actually runs (that is [`sweep_due`], which tracks a
/// monotonic deadline once a stage is known; see the module doc's closing
/// section for why). Kept as its own function and still `pub` because it is
/// independently useful — a test, or a future desk tool wanting a stateless
/// deterministic check against a `Store` it already has open, has no reason
/// to need `Shared`'s monotonic bookkeeping.
pub fn sweep_expired_stage(store: &Store, now_ms: u64) -> anyhow::Result<bool> {
    match store.pending() {
        Some(meta) if meta.expires_at <= now_ms => {
            store.clear_pending()?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// What [`serve_stage_with_config_and_gate`]'s background sweep task actually runs,
/// gate-held so it cannot interleave with a concurrent `stage` commit or
/// `cancel`. Tracks a monotonic deadline in `shared.gate`'s [`GateState`]
/// rather than comparing wall-clock time on every tick — see the module
/// doc's closing section. `now_ms()` is read only when this process has not
/// yet recorded a monotonic deadline for whatever is currently pending (a
/// fresh restart finding a stage already on disk, or the pending stage
/// having changed since this process last looked), and even then only to
/// seed the monotonic instant once.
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
    // Held around `clear_pending` alone, not around the whole function: see
    // `Shared::cross_socket_gate`'s own doc comment for the corruption
    // window this closes against a concurrent `card.sock` `consume_pending`.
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

/// Tells every connected phone that the staged build `request_id` is gone
/// without being installed. Replaying the card alone would leave it on a
/// phone's screen for ever: the poll never pushes a change to nothing, and
/// the tunnel's ring replays the last card on every reconnect.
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

/// Bridges one accepted `tokio` connection into the blocking, synchronous
/// world the rest of this module works in: `bundle::validate_bundle` reads
/// a `std::io::Read`, and `SO_PEERCRED` is read with a raw `libc` call
/// against a real file descriptor, neither of which has an async form worth
/// having here for a socket this low in traffic. `into_std` hands back a
/// stream in nonblocking mode (its own doc comment says so); `set_nonblocking
/// (false)` undoes that before the blocking task ever touches it, or every
/// read would spuriously fail with `WouldBlock`.
///
/// The semaphore permit is acquired **before** the (cheap) conversion to a
/// blocking-capable stream and held across the whole `spawn_blocking` call —
/// see the module doc's "Bounding a connection" section for why the permit
/// has to be acquired at this async layer rather than inside the blocking
/// work it bounds.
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
/// request, which gives it back: that connection is held open until the
/// phone answers, and must not starve staging.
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
    // Captured immediately, before the header or the body — see the module
    // doc's "what a stage does, and does not, prove" section for why late
    // is wrong for this specific field.
    let provenance = capture_provenance(&stream);

    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    let ack = match read_header(&mut reader, deadline) {
        Ok(header) if header.verb == "root" => {
            // The permit leaves only with a request that was put on the
            // phone. A refused request keeps it through its answer and the
            // drain below, so held-open refusals can never occupy more than
            // `max_concurrent_connections` blocking workers.
            let mut permit = Some(permit);
            let (answer, registered) = handle_root(shared, header, &writer, &mut permit);
            write_line(&mut writer, &answer)?;
            let _ = writer.shutdown(std::net::Shutdown::Write);
            if !registered {
                drain_to_deadline(&mut reader, deadline);
            }
            // A registered request's connection has already been held past
            // its deadline without a permit; it is closed now, undrained.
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

    // Logged here, before the write below can fail, so a refusal is on
    // record even if the ack never actually reaches the caller (which is
    // exactly the failure mode this round's fix, just below, closes —
    // before it, a refused connection could leave nothing in this log at
    // all: `handle_stage` returns a `StageAck`, never an `Err`, so the
    // `tracing::warn!` around this function's own caller in
    // `serve_stage_with_config_and_gate` never sees a refusal, only an I/O
    // failure).
    if !ack.ok {
        tracing::warn!(
            error = ack.error.as_deref().unwrap_or("<no reason given>"),
            "stage.sock: refused a request"
        );
    }
    write_ack(&mut writer, &ack)?;

    // The ack is written, but the caller may still be mid-upload — a
    // refusal decided before the whole bundle has arrived (an oversized or
    // disallowed entry, the pending-slot pre-check above, any validation
    // failure that fires before end of stream) is exactly this shape, and
    // the caller has no way to know the connection is already effectively
    // over. Simply dropping `writer`/`reader` here would race that: a
    // `close` while the kernel still holds unread input for this socket
    // sends an abortive `RST` rather than a clean `FIN`, and an `RST`
    // discards *this process's own* unacknowledged send buffer along with
    // it — the ack just written can be exactly what never arrives. Measured
    // against a real daemon and a real oversized-entry bundle: the caller
    // saw a bare connection reset and never the refusal reason inside it.
    // Shutting down the write half first (a half-close, not a `close`) lets
    // whatever was already sent be delivered normally; draining whatever
    // the caller still sends — bounded by the same `deadline` as every
    // other read on this connection — then lets its own write finish
    // (or time out) rather than break.
    let _ = writer.shutdown(std::net::Shutdown::Write);
    drain_to_deadline(&mut reader, deadline);
    Ok(())
}

/// Reads `reader` to end of stream, or until `deadline`, discarding
/// everything. See the call site in [`handle_connection_blocking`] for why
/// this exists. Bounded two ways: `deadline`, checked before each read, and
/// the read timeout already set on the underlying stream (so a caller that
/// falls silent mid-upload — as opposed to one still genuinely sending —
/// cannot hold this open past that either).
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

/// Reads the header line under [`MAX_HEADER_BYTES`] and `deadline`, bounded
/// with [`Read::take`] the same way `bundle::read_capped` bounds
/// `meta.json` — so a caller that never sends a newline is refused rather
/// than read from forever, and the amount ever buffered for this purpose is
/// capped regardless of what the caller actually sends. Builds a `Vec<u8>`
/// rather than pushing into a `String` directly: a header byte is not known
/// to be a single-byte UTF-8 character until the whole line has been read
/// and validated as UTF-8 together, and widening it as Latin-1 (`byte as
/// char`) — an earlier version of this function did exactly that — mangles
/// any non-ASCII byte and reports it as invalid JSON, which is not what
/// went wrong.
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
    // Only `root` carries an argument list; the other verbs keep their cap.
    if header.verb != "root" && len > MAX_HEADER_BYTES {
        anyhow::bail!("header line exceeds {MAX_HEADER_BYTES} bytes");
    }
    Ok(header)
}

// ------------------------------------------------------------------- root

/// The one answer line a `root` connection is sent. Every answer carries
/// `outcome`; an older updater's error line has none, which is how the
/// resident's client tells the two apart.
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

/// A resident asks to run one command as root. The request is checked,
/// registered as the one card on the phone, and the connection is then held
/// (outside the connection deadline, without its semaphore permit) until
/// the phone answers, the card expires, or the caller hangs up.
///
/// `permit` is taken (released) only once the request is registered; every
/// refusal leaves it with the caller. The `bool` says whether it was.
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

/// The checks and the registration of a `root` request; a refusal is the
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

/// Waits for the phone, checking the caller and the card's expiry every
/// [`root::LIVENESS_TICK`]. A read timeout is never consulted: silence is
/// not a hang-up.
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
                // Either call is a no-op once the slot has moved on (a
                // command running for this request keeps running whatever
                // the caller does); the answer arrives on the channel.
                if Instant::now() >= registration.deadline {
                    shared.root.expire(&id);
                } else if root::hung_up(stream) {
                    shared.root.withdraw(&id);
                }
            }
        }
    }
}

// ------------------------------------------------------------------ stage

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
/// hashing and validating it in the same pass, and — only on success —
/// commits it as the pending stage. The scratch file is removed on every
/// path that does not end in a successful commit, so a hostile or merely
/// truncated upload never leaves a stray copy of its bytes on disk, and
/// never occupies the one pending slot.
fn do_stage(
    shared: &Shared,
    reader: &mut impl Read,
    provenance: String,
    deadline: Instant,
) -> anyhow::Result<StagedMeta> {
    // A cheap occupancy pre-check: if a stage is already pending, this
    // attempt cannot possibly win the slot — `Store::record_stage`'s own
    // occupancy check (run again, unconditionally, after the upload below)
    // refuses it either way. Checking first means a caller that cannot win
    // is told so before it streams up to `bundle::MAX_BUNDLE_BYTES`
    // (512 MiB) into a scratch file for nothing: measured against a real
    // daemon, six concurrent stagers left five of six streamed in full
    // before ever being refused "already pending". Advisory, not
    // authoritative — this can race a concurrent stage that commits between
    // this check and the real one below, in which case the real, gate-held
    // check after the upload is what actually refuses it, exactly as it
    // always has; this pre-check only ever narrows how often that slower
    // path is reached, never replaces it.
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
    // Whether or not it validated, every byte read so far is on disk at
    // `scratch_path` (or the attempt to write one there is what failed).
    // Fsync before either committing it or deleting it: a crash right after
    // a successful validation must not be able to lose the very bytes the
    // manifest's hash describes.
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

/// A refusal reason a stager is told, distinguishing a bundle that failed
/// its own format rules from every other kind of failure this function can
/// hit (an I/O error writing the scratch file, say) only by the string a
/// caller sees — nothing downstream branches on which one this was, so one
/// error type is enough.
fn stage_refusal(err: BundleError) -> anyhow::Error {
    anyhow::anyhow!("bundle refused: {err}")
}

// ----------------------------------------------------------------- cancel

/// Clears the pending stage, but only for a caller that names it: `cancel`
/// with no `request_id`, or the wrong one, while a stage is pending is
/// refused outright rather than treated as "clear whatever is there."
///
/// This closes a real hole, measured end to end: an
/// id-less `cancel` used to clear whatever was currently pending
/// unconditionally, which let any caller on this open socket clear the
/// stage the operator was actively looking at on a card and put different
/// bytes under a fresh id moments later. The operator's stale card still
/// cannot be *installed* against new bytes — the signature binds
/// `(request_id, bundle_sha256, serial)` — but the damage was a card
/// corresponding to nothing, and an unbounded denial-of-card: a cancel loop
/// meant an honest stager's bundle never stayed in front of the operator
/// long enough to be shown at all. Requiring the id closes both: a caller
/// can only clear a stage it was actually told the id of (an honest stager
/// gets it back in its own `stage` ack), and a stage nobody has told this
/// caller about is simply not this caller's to clear.
///
/// `cancel` with nothing pending remains a harmless no-op regardless of
/// what `request_id` (if any) was supplied — there is no card for a
/// mismatched id to protect when nothing is pending at all.
fn handle_cancel(shared: &Shared, request_id: Option<&str>) -> StageAck {
    let mut state = shared.gate.lock().unwrap_or_else(|e| e.into_inner());
    let Some(meta) = shared.store.pending() else {
        return StageAck::cancelled(false);
    };
    match request_id {
        Some(id) if id == meta.request_id => {
            // Held around `clear_pending` alone — see
            // `Shared::cross_socket_gate`'s own doc comment.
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

// ------------------------------------------------------------- request_id

/// Mints a `request_id`: 128 bits from the OS random source, hex encoded.
/// See the module doc's closing section for why this is the only place this
/// value may come from. Matches the pattern `crates/tunneld/src/registry.rs`
/// uses for its own tokens (`rand::rngs::OsRng.fill_bytes` then
/// `hex::encode`), not `rand::thread_rng()` — a userspace PRNG reseeded from
/// the OS source is an unnecessary extra hop for a value this security
/// property depends on when the OS source is available directly.
fn mint_request_id() -> String {
    let mut raw = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    hex::encode(raw)
}

// ------------------------------------------------------------ scratch I/O

/// A path in the system temp directory, named from 128 bits of its own
/// randomness so two concurrent stagers never collide on it — matches the
/// precedent `crates/tunel-cp/src/bin/tunel-resident.rs` already sets for a
/// scratch file this daemon does not want to route through `Store`'s own
/// (private) root before a bundle has validated. `create_new` below (not
/// `create`) is what makes the random name load-bearing rather than
/// decorative: opening fails outright if anything — including a symlink an
/// attacker managed to pre-place at this exact 128-bit name — already sits
/// there, rather than silently following or truncating it.
fn scratch_path() -> anyhow::Result<PathBuf> {
    let mut raw = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    Ok(std::env::temp_dir().join(format!(
        "{SCRATCH_PREFIX}{}{SCRATCH_SUFFIX}",
        hex::encode(raw)
    )))
}

/// Removes any `tunel-updated-stage-*.incoming` scratch file older than
/// [`SCRATCH_STALE_AGE`] from the system temp directory. Called once at
/// [`serve_stage_with_config_and_gate`] startup, never on a timer — see the module
/// doc's "Bounding a connection" section for why this exists at all
/// (nothing else in this module ever sweeps a scratch file, only `staged/`
/// itself) and why the age gate matters: a fresh scratch file belongs to a
/// connection this process might itself still be serving (impossible at
/// true startup, before any connection has been accepted — but this
/// function is also what a test calls directly, where several servers can
/// share one system temp directory), while a file old enough predates
/// anything `connection_deadline` could still be holding open.
///
/// Best-effort throughout: a directory that cannot be listed, or one entry
/// that cannot be inspected or removed, is skipped rather than failing the
/// whole sweep — the daemon must still start.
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

/// A [`Read`] wrapper that copies every byte it yields into `file` as it is
/// read, so quarantining the bytes and hashing/validating them
/// (`bundle::validate_bundle`, reading through this wrapper) happen in the
/// same pass over the same bytes — the connector is never in a position to
/// change what it sent between the moment this module hashed it and the
/// moment it landed in `staged/`, because there is no such moment: they are
/// the same read. Also enforces `deadline` on every call — see the module
/// doc's "Bounding a connection" section: `set_read_timeout` alone bounds a
/// single call, not the whole transfer, and a hostile sender trickling one
/// byte just under that timeout at a time would otherwise hold this thread
/// (and this scratch file) indefinitely.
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

// --------------------------------------------------------------- identity

/// Kernel-reported identity of the peer of `stream`. Every field best-effort
/// — `None` rather than an error, because a provenance hint that cannot be
/// determined must not fail an otherwise-valid stage.
struct PeerIdentity {
    pid: Option<i32>,
    uid: Option<u32>,
}

/// Reads `SO_PEERCRED` off `stream`. Infallible by signature, not just in
/// practice: every branch is a `PeerIdentity`, never a propagated error, so
/// a caller cannot mistake "no peer identity" for a reason to refuse the
/// connection.
fn read_peer_identity(stream: &StdUnixStream) -> PeerIdentity {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `stream`'s descriptor is owned by `stream` and outlives this
    // call; `cred` is a `ucred` and `len` names exactly its size, matching
    // `crates/tunel-cp/src/launcher.rs`'s `Peer::of`, which this reimplements
    // rather than imports (see the module doc for why).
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

/// A human-legible, explicitly best-effort account of what staged this
/// bundle: the peer's cgroup membership (a resident unit vs. an interactive
/// session) and its uid — this socket is documented as open to the
/// operator's own UID, so naming *which* uid actually connected is worth a
/// caller seeing even though nothing here enforces it. Never a claim of
/// authentication — see the module doc's "what a stage does, and does not,
/// prove" section.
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

/// Reads a resident unit's name out of `cgroup` text (the same shape
/// `/proc/<pid>/cgroup` and `crates/tunel-cp/src/launcher.rs`'s
/// `cgroup_names_unit` both read), or reports an interactive session when no
/// segment matches `resident-*.service`. The "best-effort, unauthenticated"
/// caveat is added once, centrally, by [`capture_provenance`] — this
/// function only classifies.
/// The resident a cgroup belongs to: `<id>` from a `resident-<id>.service`
/// path segment. A label for the card, not a boundary.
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

// --------------------------------------------------------------- in-module tests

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
    // `strip_prefix("nonexistent-")` so no segment ever matches. Run: this
    // fixture (which does have a `resident-abc123.service` segment) falls
    // through to the "interactive session" branch instead, and the
    // assertion above fails. Reverted after confirming the failure.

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
    // Mutation: in `classify_cgroup`, change the loop's condition so it
    // matches any segment ending in `.service` rather than specifically
    // `resident-*.service` (e.g. `segment.ends_with(".service")`). Run: this
    // fixture's `user@1000.service` segment now matches, the function
    // returns a "resident unit" label naming `user@1000`, and both
    // assertions above fail. Reverted after confirming the failure.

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
    // This test alone does *not* defend against a predictable generator: a
    // monotonically increasing counter never repeats either, which is
    // provable directly — an `AtomicU64` counter formatted as
    // `format!("{:032x}", n)` is the same length, the same character set,
    // never repeats, and passed this test (and every other test in this
    // crate) unchanged. That is what
    // `mint_request_id_output_is_not_distinguishable_from_a_counter_by_shape_alone`
    // below exists to catch — see its own comment.

    #[test]
    fn mint_request_id_output_is_not_distinguishable_from_a_counter_by_shape_alone() {
        // The property `mint_request_id_is_128_bits_of_lowercase_hex` and
        // `mint_request_id_does_not_repeat_across_many_calls` check —
        // correct length, correct alphabet, no repeats — is *shape*, and a
        // plausible, deliberately predictable generator can have the exact
        // same shape: replacing this function's body with a
        // monotonically increasing `AtomicU64` counter, hex-padded to 32
        // characters, passes the whole crate's suite (this file included,
        // before this test existed). What a counter — or
        // a millisecond timestamp, or any other "nicer" sequential id —
        // cannot fake is *distribution*: its outputs are close together in
        // value and arrive in sorted order. This is the property this
        // crate's replay defence actually rests on (`crates/tunel-updated/
        // src/store.rs`'s module doc: the store does not itself enforce
        // one-shot use of a `request_id`; unpredictability is the whole of
        // that contract, and until this test existed it was checked by
        // exactly zero tests).
        //
        // Two independent, deterministic-not-statistical checks on a
        // sample of consecutive calls — the same call pattern `do_stage`
        // actually uses, one mint per stage attempt:
        const N: usize = 24;
        let ids: Vec<u128> = (0..N)
            .map(|_| {
                u128::from_str_radix(&mint_request_id(), 16)
                    .expect("32 lowercase hex characters parse as a u128")
            })
            .collect();

        // 1. Not monotonic, in either direction. A plain counter (up or
        // down) fails this on every run, deterministically. A genuinely
        // random sequence of N independent 128-bit values comes out sorted
        // by chance with probability 1/N! — on the order of 10^-24 for
        // N=24, which will not flake in this suite's lifetime.
        let increasing = ids.windows(2).all(|w| w[0] < w[1]);
        let decreasing = ids.windows(2).all(|w| w[0] > w[1]);
        assert!(
            !increasing && !decreasing,
            "mint_request_id's output must not be monotonic across {N} consecutive calls              (increasing={increasing}, decreasing={decreasing}): {ids:x?}"
        );

        // 2. Not close together in value. Any practical sequential
        // generator — a counter, a millisecond timestamp, a serial number —
        // advances by a small amount between consecutive calls; the
        // sequential generator's counter advances by exactly 1 every time. For 128-bit
        // values actually drawn from `OsRng`, the largest gap among 23
        // consecutive pairs is all but certain to exceed 2^32 (a smaller
        // gap has probability on the order of 2^32 / 2^128 per pair — again
        // not a real flake risk), while a generator that never advances by
        // more than a few billion per call — true of every adversary named
        // above — fails this on every single pair, not just on average.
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
    // Property: `mint_request_id`'s output is not merely correctly shaped
    // but distributed like unpredictable bits, which is the actual
    // property this crate's replay defence depends on (see the test's own
    // comment above and the module doc's "request_id contract" section).
    // Mutation (performed and reverted; see the task report): replace
    // `mint_request_id`'s body with
    // `format!("{:032x}", COUNTER.fetch_add(1, Ordering::Relaxed))` off a
    // `static COUNTER: AtomicU64` — the exact adversary that proves this
    // gap exists. Run: `ids` comes out
    // strictly increasing (`increasing = true`), so the first assertion
    // fails immediately; independently, every consecutive gap is exactly
    // `1`, so the second assertion (`max_gap > 2^32`) would also fail on
    // its own. Reverted after confirming the failure.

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
        // Wall clock says this is already long expired (`expires_at: 1`) --
        // if `sweep_due` read wall-clock time for its decision, it would
        // clear this immediately.
        shared
            .store
            .record_stage(stage_meta("req-1", 1), &bytes_path)
            .unwrap();
        // A monotonic deadline far in the future: what `sweep_due` must
        // actually honour instead.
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

    // Property: once a monotonic deadline is recorded, `sweep_due`'s
    // decision comes from it, not from `StagedMeta::expires_at`. Mutation:
    // in `sweep_due`, drop the `Some((id, instant)) if *id ==
    // meta.request_id => *instant` arm and always recompute `instant` fresh
    // from `meta.expires_at` (i.e. revert to wall-clock comparison every
    // tick). Run: this fixture's `expires_at: 1` is long in the past, so
    // the reverted code clears it immediately and
    // `shared.store.pending().is_some()` fails. Reverted after confirming
    // the failure.

    #[test]
    fn sweep_due_seeds_a_missing_monotonic_deadline_from_the_wall_clock_once() {
        let (dir, shared) = temp_shared();
        let bytes_path = dir.path().join("incoming.bundle");
        fs::write(&bytes_path, b"bytes").unwrap();
        // Not yet expired by wall clock (an hour out), and this process has
        // no monotonic record for it -- simulates a daemon restart finding
        // a stage already on disk from a previous run.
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
    // Property: a stage found pending with no monotonic record yet (a
    // restart) is seeded rather than either cleared unconditionally or
    // left forever unswept. Mutation: in `sweep_due`, change the fallback
    // arm to always treat a missing/mismatched record as "already due"
    // (`Instant::now()`, i.e. immediately expired) rather than seeding from
    // `meta.expires_at`. Run: this fixture's not-yet-expired stage is
    // cleared on the very first sweep after being discovered, and the
    // second assertion fails. Reverted after confirming the failure.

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
