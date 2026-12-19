//! Owns resident launch and stop, the registry, trace storage, and the tunnel
//! link. Frames are stored before delivery, and residents are registered
//! before launch, so every observed trace record is durable and every launch
//! attempt has a stop target in the registry.

mod approvals;
mod commands;
#[cfg(feature = "testing")]
pub(crate) use commands::{COMPACT_DELIVERY_FAILED, SESSION_DIRECTORY_UNREADABLE};
mod config;
pub(crate) mod coordinator;
pub(crate) mod daemon_parts;
pub(crate) mod diagnostics;
pub(crate) mod dictation;
pub mod disk_guard;
mod dispatch_state;
pub(crate) mod found;
mod grants;
mod held_import;
mod launch;
pub(crate) mod launch_models;
mod lifecycle_claims;
pub(crate) mod link;
#[cfg(debug_assertions)]
mod lock_order;
mod messaging;
mod native_events;
pub(crate) mod native_ops;
mod natives;
pub(crate) mod outbox;
mod pending_outcomes;
mod process;
mod reconcile;
/// Public because `RefusalOutcome` is part of the call's contract: three of its
/// four variants mean no trace record exists, and a caller must be able to
/// name them.
pub mod refusal;
mod registry_gate;
mod resident_ops;
mod retirement_ops;
mod retirement_state;
mod shim_events;
mod shims;
mod shutdown;
mod spawns;
mod stop_resume;
#[cfg(feature = "testing")]
mod test_hooks;
mod trace;
/// Visible to the crate rather than to this module alone, so that
/// `crate::testing` can re-export the record types under the `testing`
/// feature. The conformance generator is an integration test, which is a
/// separate crate, and it generates the imported vocabulary's vectors by
/// constructing and serializing these types, which it cannot do through a
/// module only `daemon` can name. The module stays crate-private, so no path
/// to it exists outside the `testing` feature.
pub(crate) mod transcript;
mod usage_state;
mod write_file;

#[cfg(feature = "testing")]
use crate::adapter::ShimToCp;
pub use crate::app::supervisor::AppConfig;
use crate::app::supervisor::{AppSupervisor, AppUnits};
use crate::launcher::{Liveness, ResidentLauncher, StopOutcome};
use crate::lifecycle;
use crate::lockfile::FileLock;
use crate::registry::{ResidentRecord, ResidentState};
use crate::store::{TraceStore, MAX_CHUNKED_BYTES};
use approvals::Approvals;
pub(crate) use approvals::RevalidatedGrant;
pub use config::{unrecognised_config_keys, CpConfig, HEARTBEAT_MAX_MS, HEARTBEAT_MIN_MS};
use daemon_parts::{DaemonParts, DaemonTuning, NotInOneShot};
use dispatch_state::Dispatch;
#[cfg(feature = "testing")]
pub use held_import::on_mark_written;
use launch::LaunchOptions;
use lifecycle_claims::{Lifecycle, LifecycleClaim, LocalClaim};
use link::Link;
use outbox::Outbox;
use pending_outcomes::PendingOutcomes;
use process::{
    bind_adapter_socket, install_stop_signals, invoking_user, singleton_guard, tunel_cp_bin,
    wait_for_stop_signal, WakeOnDrop,
};
// A test names the cap directly. It is re-exported here, not only through
// `crate::testing`, because it is a limit on production behaviour, not a
// test helper.
pub use outbox::OUTBOX_CAP;
use proto::frame::{now_ms, Frame, PROTO_V};
use proto::harness::Harness;
use proto::link::CpToTun;
#[cfg(feature = "testing")]
use proto::link::TunToCp;
use proto::payload::Activity;
use registry_gate::RegistryGate;
pub use resident_ops::{
    INDEPENDENT_DELEGATION_TREE_MEMORY_BUDGET, MAX_GLOBAL_RUNNING_RESIDENTS,
    MAX_INDEPENDENT_DELEGATION_DEPTH, MAX_INDEPENDENT_DELEGATION_TREE_RESIDENTS, MAX_QUEUED_SPAWNS,
    MAX_SPAWN_WORKERS,
};
use shims::{ShimWrite, Shims};
use shutdown::Shutdown;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use trace::Trace;
use usage_state::UsageState;

/// The file, under `store_dir`, that holds the nonces of the signed commands
/// already carried out.
///
/// It is a fixed name rather than a config key, because only this process
/// writes the file, and a deploy bundle carries no configuration file that
/// could name it.
const NONCE_LOG_FILE_NAME: &str = "nonces.log";

/// The reason a chat ack carries when no shim is connected for the session.
/// The app draws it after "Not delivered — ", so it is a clause, not a
/// sentence.
pub(crate) const CHAT_NOT_CONNECTED: &str = "session not connected. Try again.";
/// The reason a chat ack carries when no worker was free, so nothing was
/// attempted. It is a clause, for the same reason.
pub(crate) const CHAT_BUSY: &str = "busy. Try again.";
/// The compact and model-switch acks' counterpart of `CHAT_NOT_CONNECTED`.
/// Those sheets draw the detail on its own, so it is a whole sentence.
pub(crate) const COMMAND_NOT_CONNECTED: &str = "Session not connected. Try again.";
/// The compact and model-switch acks' counterpart of `CHAT_BUSY`.
pub(crate) const COMMAND_BUSY: &str = "Busy. Try again.";

/// A pick-up refused because the session may still be running.
pub(crate) const PICK_UP_STOP_FIRST: &str = "Stop it first, then pick it up.";

/// The text a refused launch sends to the phone, which shows it after
/// "<name> not started: ".
///
/// Each is the outermost layer of the error, so `to_string` returns only this
/// clause, while the underlying cause (the resolved path, the holder of a
/// name, the probe that refused) stays in the error chain the log prints.
pub(crate) mod launch_refusal {
    pub(crate) const NO_FOLDER: &str = "no folder chosen";
    pub(crate) const NOT_A_COORDINATOR: &str = "This harness version can’t be a coordinator.";
    pub(crate) const NOT_SET_UP: &str = "no folder is set up for launching";
    pub(crate) const OUTSIDE: &str = "That folder is outside the allowed area.";
    pub(crate) const UNUSABLE: &str = "folder can’t be used";
    pub(crate) const MISSING: &str = "folder missing";
    pub(crate) const NOT_CREATED: &str = "folder couldn’t be created";
    pub(crate) const NOT_A_FOLDER: &str = "not a folder";
    pub(crate) const NAME_TAKEN: &str = "name already in use";
    pub(crate) const NAME_TOO_LONG: &str = "name too long";
    /// It does not say "try again", because the causes it covers include the
    /// server's own configuration, which a retry cannot fix.
    pub(crate) const FAILED: &str = "harness failed to start";
    /// No worker was free, so nothing was attempted.
    pub(crate) const BUSY: &str = "Busy — try again.";
    /// A provider this build does not recognise, or Ollama requested with a
    /// harness other than Codex. Ollama, the only provider, runs only under
    /// Codex.
    pub(crate) const BAD_PROVIDER: &str = "Ollama works only with Codex";
    /// The sandbox on the server is missing, older than this control plane,
    /// or could not create its namespace. The fix is to run the installer
    /// again at the desk, never to start the resident without the sandbox.
    pub(crate) const SANDBOX: &str =
        "The sandbox on the server is missing or out of date. Run the installer again at the desk.";
    /// A provider was named without a model. The harness's own default model
    /// is one the provider does not serve, so nothing is started.
    pub(crate) const NO_MODEL: &str = "no model was chosen";
}

/// A launch that started: the resident, and the row and model the launch
/// parsed, so a caller recording what was used reads them from here and never
/// parses the request again.
#[derive(Debug, Clone)]
pub(crate) struct Launched {
    pub(crate) model_id: String,
    pub(crate) row: crate::launch_models::LaunchRow,
    /// `None` when the launch named no model, a blank one included.
    pub(crate) harness_model: Option<String>,
}

/// The provider and model a launch requested, as the signed payload named
/// them. The words are not yet validated.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct LaunchModel<'a> {
    pub(crate) provider: Option<&'a str>,
    pub(crate) harness_model: Option<&'a str>,
}

struct CancelNativeHooks<BeforeFinalCheck, AfterPreparation, AfterWriteEntry, Write> {
    before_final_check: BeforeFinalCheck,
    after_preparation: AfterPreparation,
    after_write_entry: AfterWriteEntry,
    write: Write,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnerHardStopIntentResolution {
    /// No durable intent is present, so the caller's ordinary event may run.
    NoIntent,
    /// An intent was resolved, and this invocation must discard any event or
    /// launcher observation it computed earlier.
    Handled,
    /// A matching intent was committed as an operator hard Stop. The first
    /// check after EOF may still publish the exit announcement when the state
    /// calls for one. Later checks must only discard their generic event,
    /// which was already published.
    GoneCommitted,
}

fn new_authority_generation() -> String {
    format!("{}-{}", now_ms(), hex::encode(rand::random::<[u8; 16]>()))
}

/// The maximum number of blocking inbound worker threads, so inbound frames
/// cannot exhaust the daemon's threads.
pub const MAX_INBOUND_WORKERS: usize = 32;

/// A caller requests the
/// next page from the reply's last sequence.
pub const MAX_HISTORY_FRAMES: usize = 512;

/// Keeps serialized history envelopes below the Noise message ceiling. This
/// limits a *page*, not a piece. `MAX_DELIVER_BYTES` in `store.rs` is the
/// per-piece ceiling both delivery paths share.
pub const MAX_HISTORY_BYTES: usize = 48 * 1024;

/// The maximum size of the tail sent in answer to a subscribe.
///
/// A range reply is one `History` envelope carried in a single Noise message
/// and must fit in one. A tail is relayed to the phone as one message per
/// frame, so no single message limits it. Its limit is instead how much trace
/// it is reasonable to send to a phone that has just opened a session.
///
/// The largest record the store ever sends whole always fits. A smaller limit
/// would make the newest record of a channel undeliverable rather than only
/// large.
pub const MAX_TAIL_BYTES: usize = 2 * 1024 * 1024;
const _: () = assert!(MAX_HISTORY_BYTES < MAX_TAIL_BYTES && MAX_CHUNKED_BYTES <= MAX_TAIL_BYTES);

/// The longest the connection-close handler polls the launcher for
/// confirmation that the unit is gone.
pub const LOST_RESIDENT_DEADLINE: Duration = Duration::from_secs(3);
const LIVENESS_POLL: Duration = Duration::from_millis(50);

/// The time a launch has for its shim to connect. It does not limit the time
/// to the model's first output.
const STARTUP_DEADLINE_MS: u64 = 60_000;
const _: () = assert!(crate::ollama::OLLAMA_LOAD_TIMEOUT.as_secs() * 1000 < STARTUP_DEADLINE_MS);

/// How long reconciliation leaves a record in a state other than `Starting`
/// to the process that wrote it, before reconciling the record itself.
///
/// A kill declares its intent, runs and confirms, and a recorded exit leaves a
/// unit that remains visible briefly. Both finish well inside this window. A
/// launch is the only operation that needs the far longer window above, and
/// making every state wait that long would only leave a wrong row on screen
/// for longer.
const SETTLE_DEADLINE_MS: u64 = 10_000;

/// How far before a record's own `state_since` the ceiling-kill journal read
/// begins.
///
/// The kill happens before the record that describes it is written: the
/// cgroup is emptied, the shim's connection closes, and only then does the
/// control plane write `Stopped`. Measured on 7 September 2026, systemd's
/// verdict was journalled at 16:56:52.574 and the record was stamped at 16:56:52.619,
/// 45 ms later. That read found the line only because `oom_journal_argv`
/// truncates its `--since` to whole seconds, which is chance rather than a
/// margin: the same 45 ms across a second boundary starts the window after the
/// line it looks for. One second of explicit lookback makes the ordering
/// irrelevant.
///
/// It is small, for the reason `oom_killed_by_journal` gives: a journal entry
/// carries no launch identity, so a window reaching back to a previous unit
/// of the same name would attribute that unit's kill to this record.
const OOM_LOOKBACK_MS: u64 = 1_000;

/// The sentence shown to the operator for a unit that has begun stopping and
/// has not finished, in plain words rather than systemd's.
///
/// It names the actual cause. The kill signals the whole cgroup, so a unit
/// still `deactivating` this long afterwards contains a process that has not
/// exited. `deactivating` is a systemd term about a unit and tells a person
/// nothing they can act on.
const SETTLING_NOTE: &str = "waiting for a child process to exit";

/// A kill runs between the declaration before it and the confirmation after
/// it, and nothing writes the record in between. A reconciliation pass that
/// acted on a record during that interval would see an unchanged generation
/// stamp, pass its own re-read, and record the handoff as one whose kill
/// produced no result. The settle window keeps a pass out of that interval,
/// but only while the window is longer than the kill.
///
/// Only the time budget that runs after the declaration is counted. A shim
/// closing runs on its own thread and changes no record in either handoff
/// state, so its deadline is not part of this.
///
/// This checks the constants only. A pass can still be delayed into the
/// interval by a registry transaction waiting for a one-shot CLI that holds
/// the file lock, which no compile-time check can cover.
const _: () = assert!(
    SETTLE_DEADLINE_MS
        > crate::launcher::STOP_DEADLINE.as_millis() as u64
            + crate::launcher::CHECK_GRACE.as_millis() as u64,
    "the settle window must outlast the kill path, or a handoff mid-kill is written off"
);

/// How long a resident's request waits for the operator before the tunnel
/// answers it as expired.
///
/// It is long enough that a phone in a pocket does not cause a refusal, and
/// short enough that a forgotten request does not hold a unit for a working
/// day. The expiry answer states that the operator did not respond rather
/// than denying, so the model treats it as the operator's absence and stops
/// rather than trying another approach.
pub const APPROVAL_EXPIRY: Duration = Duration::from_secs(15 * 60);
/// Maximum number of durable phone-approved write-grant cards held globally.
/// Harness permission requests do not consume this separate budget.
pub const MAX_PENDING_WRITE_GRANTS: usize = 64;

/// How long a compact may go unanswered before it is acked `Unanswered`.
///
/// An expiry ends nothing on the phone. The request is kept as late, its
/// outcome is still published when the harness sends one, and the phone keeps
/// the Compact button on Compacting… until then or until the resident stops.
///
/// It is generous, and based on a measurement. A compaction is a
/// summarization call over the whole conversation: one observed on Claude Code
/// 2.1.251 took 51 seconds, during which the harness printed nothing, and the
/// shim's answer cannot be sent until the harness prints its next line. A
/// thirty-second deadline would have expired on that compaction.
///
/// It is finite so a pending entry cannot outlive a shim that never answers,
/// such as one too old to recognise the instruction: a deploy does not
/// restart a running resident, and an older shim logs an unrecognised message
/// at `debug`. What then remains is one late nonce per resident.
///
/// The sweep runs from `reconcile_loop`, never the heartbeat. The phone needs
/// the heartbeat answered when the user manager is unresponsive, which is
/// exactly when the operator reaches for the kill switch. So `Unanswered`
/// arrives up to one `RECONCILE_INTERVAL` after this deadline, and the
/// phone's own deadline must exceed the sum of the two.
pub const COMPACT_OUTCOME_DEADLINE: Duration = Duration::from_secs(180);

/// How long a model switch may go unanswered before the operator is told that
/// no outcome arrived.
///
/// It is swept the same way as [`COMPACT_OUTCOME_DEADLINE`], with the app's own
/// timeout deliberately above it. It exists for
/// the same case, which is more likely here: a deploy does not restart a
/// running resident, and a shim that predates this instruction logs it at
/// `debug` and never answers. A sheet that waits forever looks like a control
/// that worked.
///
/// **The margin is thin.** This deadline plus one `RECONCILE_INTERVAL` is only
/// a little below the app's own timeout for the switch.
///
/// **An expiry does not prove the switch failed.** It tells the operator the
/// outcome is unknown, and the switch may still have been accepted. On the
/// harness that carries the model as a parameter of a turn not yet started,
/// "accepted" and "running on the new model" are already different facts, so
/// this reports the one it can observe.
///
/// The sweep runs from `reconcile_loop`, never the heartbeat. The phone needs
/// the heartbeat answered when the user manager is unresponsive, which is
/// exactly when the operator reaches for the kill switch. So `Unanswered`
/// arrives up to one `RECONCILE_INTERVAL` after this deadline, and the
/// phone's own deadline must exceed the sum of the two.
pub const SET_HARNESS_MODEL_DEADLINE: Duration = COMPACT_OUTCOME_DEADLINE;

/// How often records are reconciled against the launcher.
///
/// It has its own cadence because it runs on its own thread. A pass costs one
/// launcher probe per record it examines, and the heartbeat the phone watches
/// for the kill switch must never wait behind those probes.
const RECONCILE_INTERVAL: Duration = Duration::from_secs(30);

/// How long the reconciliation thread sleeps between checks of the registry
/// file, within its `RECONCILE_INTERVAL` park.
///
/// The sweep's cadence is unchanged. This slices only the *drain's* cadence.
/// A one-shot CLI, above all `tunel-cp handoff`, kills its resident, waits
/// until it is confirmed gone, and only then records the transition's pending
/// trace mark under the registry lock. The daemon's own drain has already run
/// by then, when the shim socket closed, and found nothing. Without checking
/// the file, the mark would wait the whole interval, so the operator would see
/// the row change and read the reason up to one `RECONCILE_INTERVAL` later.
///
/// **The actual cadence is about once per heartbeat while residents are
/// active, not once per one-shot.** The heartbeat saves trace activity into
/// the registry on most ticks, so any active resident changes the file and
/// triggers a drain, which is one registry read that finds nothing pending.
/// The drain's own clearing write changes the file once more, and the next
/// check finds nothing new. That is the cost: a registry read at roughly the
/// heartbeat's rate on a busy control plane, not a launcher probe per record,
/// which the interval above exists to limit and this deliberately does not
/// perform.
const REGISTRY_WATCH_SLICE: Duration = Duration::from_millis(250);

/// One directory offered as a place to launch.
#[derive(Debug, Clone)]
pub struct BrowseEntry {
    pub name: String,
    /// The number of residents working here, for display only. A launch
    /// checks occupancy again under the registry lock.
    pub sessions: usize,
    /// Directory mtime in ms since the epoch, or 0 when stat fails.
    pub modified: u64,
}

/// What one directory looks like to a device choosing where to launch.
#[derive(Debug, Clone)]
pub struct Listing {
    pub path: PathBuf,
    /// `None` at the root. The app offers no way up when it is `None`, without
    /// computing containment itself.
    pub parent: Option<PathBuf>,
    /// The resolved root used to render breadcrumbs.
    pub root: PathBuf,
    pub entries: Vec<BrowseEntry>,
    /// The number of residents already working in the listed directory
    /// itself. Each of `entries` counts a *child* directory instead.
    pub here_sessions: usize,
}

/// A native command and the activation the caller observed. Input commands
/// carry an expected generation. Control commands may use the currently
/// authorized generation.
struct NativeDispatchRequest {
    command: crate::adapter::NativeCommand,
    requested_generation: Option<u64>,
}

/// What the stop after a failed trace append achieved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UntracedStop {
    /// The launcher confirmed the unit gone (stopped, or never found) and the
    /// owner's outcome was recorded.
    Confirmed,
    /// Any other result: the lifecycle claim was not acquired, the record
    /// could not be read, or the stop was not confirmed. The resident may
    /// still be running.
    Unconfirmed,
}

pub struct Cp {
    /// Weak back-reference used only to enqueue bounded follow-up work from
    /// callbacks that intentionally receive `&Cp` rather than owning `Arc<Cp>`.
    self_ref: Mutex<std::sync::Weak<Cp>>,
    cfg: CpConfig,
    launcher: Arc<dyn ResidentLauncher>,
    resident_safety: Arc<crate::resident_slice::ResidentSafety>,
    /// The registry's own local ordering gate. `registry_gate.rs` documents
    /// what holding no part of `Cp` does and does not guarantee.
    registry: RegistryGate,
    store: TraceStore,
    /// The durable stores only the singleton daemon holds: native identity,
    /// coordinator messaging, retirements, spawns and write grants. `None` in
    /// a one-shot CLI process, which must not contend for or hold any of
    /// these daemon-owned file locks. Only [`Cp::daemon`] returns it.
    daemon: Option<DaemonParts>,
    /// Messages produced anywhere in the daemon, drained onto the tunnel link.
    /// It is a field rather than a delegating method, because `Cp` is not a
    /// facade: a test that needs its length or delivery target calls
    /// `cp.outbox` directly.
    pub(crate) outbox: Arc<Outbox>,
    /// The one app that may be running, and the opens and stops of it. See
    /// `app::supervisor`.
    pub(crate) apps: AppSupervisor,
    /// The activity map: batched trace activity and the last map published.
    /// `trace.rs` documents why its methods take the outbox, the store, the
    /// registry gate and the launcher as parameters rather than holding them.
    trace: Trace,
    disk_guard: Mutex<disk_guard::DiskGuard>,
    /// The connection to `tunneld`: its closure flag, the drain loop, and the
    /// redial loop. See `link.rs`.
    link: Link,
    /// The stop signal every loop that could outlive `run` watches. See
    /// `shutdown.rs`.
    shutdown: Shutdown,
    /// Live shim connections and the epoch rule that stops a stale one from
    /// removing its replacement. See `shims.rs`.
    shims: Shims,
    /// Requests a resident is blocked on, and the mirror file that persists
    /// them across a control-plane restart. See `approvals.rs`, whose doc
    /// comment states the invariant: the pending map is private to that
    /// module, so the rule that its lock is never held across a registry
    /// call, a socket write, a publish, or the mirror's own file lock is
    /// enforced by the module boundary rather than by every caller.
    approvals: Approvals,
    /// Compacts requested and not yet answered, keyed by the request's nonce.
    /// It is held in memory only: after a daemon restart no shim can answer
    /// the compact, and the phone's own deadline ends the request.
    pending_compacts: PendingOutcomes<()>,
    /// Model switches requested and not yet answered, keyed by the request's
    /// nonce. It is held in memory only, by design: a switch replayed after an
    /// outage would change the model of every later turn without the operator
    /// seeing it. The deadline turns a missing answer into an outcome, and the
    /// operator can tap again to request the switch again.
    pending_harness_models: PendingOutcomes<String>,
    /// Each resident's local lifecycle gate, and the cross-process flock
    /// that extends it to other processes. See `lifecycle_claims.rs`.
    ///
    /// The order these claims take with every other lock is written once, in
    /// `lock_order.rs`, and checked there in debug builds. A read used only to
    /// locate an owner is completed before these claims are acquired.
    /// Registry transactions never span launcher or socket I/O. Trace writes
    /// and publishing can happen under the claims: `settle_write_grants_after_stop`
    /// writes grant markers under the gate and flock, and `on_native_child`
    /// publishes the model list under the owner's gate, flock and native
    /// projection.
    lifecycle: Lifecycle,
    /// The state command dispatch keeps: stops in progress and spent nonces.
    /// See `dispatch_state.rs`.
    dispatch: Dispatch,
    /// The lock that proves exclusive daemon ownership for the daemon's
    /// lifetime. Absent for one-shot commands.
    _singleton: Option<Arc<FileLock>>,
    /// Every test-only hook, in one place. See `test_hooks.rs`.
    #[cfg(feature = "testing")]
    pub(crate) test_hooks: test_hooks::TestHooks,
    /// The account residents run as, and its home.
    user: String,
    home: PathBuf,
    dictation_vocabulary: PathBuf,
    pub(crate) dictation: dictation::Bridge,
    /// Held periods being assembled, one per model, from the items a shim
    /// forwards from a resumed thread. An entry exists from the first item to
    /// the message that marks the period complete.
    ///
    /// **It is held in memory rather than durably, and losing it is
    /// harmless.** A period buffered here and lost to a daemon restart leaves
    /// the pending import on the record, so the next pick-up imports the
    /// messages rather than losing them. Making it durable would mean writing
    /// a second copy of a conversation to disk to protect an interval measured
    /// in milliseconds, and the record already states the import is pending.
    ///
    /// Its size is the size of the thread's history, once per pick-up, and
    /// that cost was accepted with this design: only the shim can read a
    /// harness that answers over its own protocol, so the whole period crosses
    /// the socket and is discarded here if the cursor already covers it.
    held_periods: Mutex<HashMap<String, Vec<transcript::HeldItem>>>,
    /// The number of inbound frames being handled right now, so their
    /// concurrency is bounded. See [`MAX_INBOUND_WORKERS`].
    inbound_workers: Arc<AtomicUsize>,
    /// The usage-limit check and the launch picker's offers. See
    /// `usage_state.rs`.
    pub(crate) usage: UsageState,
    /// Where found Claude Code processes are read from and where their
    /// transcripts are looked for. Set while the control plane is built, before
    /// it is shared.
    pub(crate) found_scan: found::FoundScanConfig,
    /// The `tunel-sandbox` every resident is started through. Always
    /// [`crate::sandbox_policy::DEFAULT_SANDBOX_BIN`] outside tests, which set
    /// their own while the control plane is built, before it is shared.
    pub(crate) sandbox_bin: PathBuf,
    /// The unfinished whole-file saves, one per device. In memory only: a
    /// save cut by a restart is answered `incomplete` and sent again. See
    /// `write_file.rs`.
    write_uploads: write_file::Uploads,
}

pub(crate) struct SessionFileRoot {
    pub(crate) root: PathBuf,
    pub(crate) native: Option<proto::payload::NativeFileMetadata>,
}

/// The result of an attempt to answer a pending request.
///
/// There are three variants rather than a `bool`, because the two failures
/// require opposite actions from the operator. `NotPending` means there is no
/// request to answer: the card is stale and tapping it again cannot work.
/// `NotDelivered` means the request is still pending and the harness did not
/// receive the answer, so tapping again is the right action.
///
/// `Resolved` means the request is no longer pending and the outcome is in the
/// transcript. For a decision it is the closest thing to a receipt this side
/// can give: the bytes were written to a registered socket. For an expiry it
/// is not, deliberately (see [`Answered`]).
///
/// An unregistered socket gives `NotDelivered` for a decision, not
/// `Resolved`. A shim missing from the map does not prove the harness is
/// gone, because it redials, and for the same reason the daemon's
/// connection-close handling never marks a resident ended from a dropped
/// connection alone. Resolving there would remove the entry, leaving nothing
/// to expire, while a live harness kept waiting for a control response that
/// was never written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Resolved,
    NotPending,
    NotDelivered,
}

/// Who is answering a held request, which decides whether an answer that did
/// not reach the harness leaves the request pending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answered {
    /// The operator tapped a card. The entry is restored if the answer did not
    /// reach the harness (the shim may be between connections, or the harness
    /// slow to read), so the operator can tap again, and the expiry still
    /// applies if nobody does.
    ByDevice,
    /// The expiry was reached. The entry is removed whatever the write did:
    /// the request has been held for the full `APPROVAL_EXPIRY`, and an entry
    /// the sweep could not deliver but kept would be found by every later
    /// sweep, resolved and restored again, for as long as the daemon runs. The
    /// transcript still records the expiry, because a card removed from the
    /// pending set without that record would keep offering the operator
    /// controls that no longer do anything.
    ByExpiry,
}

/// A claim on one inbound worker slot, released on drop, including during a
/// panic's unwind.
pub(crate) struct WorkerSlot(Arc<AtomicUsize>);

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct GrantWorkerClaim {
    cp: Arc<Cp>,
    operation_id: String,
}

impl Drop for GrantWorkerClaim {
    fn drop(&mut self) {
        // A claim is only ever taken from the daemon's grants, so a one-shot
        // process has nothing to release.
        if let Ok(daemon) = self.cp.daemon() {
            daemon.grants().release_worker(&self.operation_id);
        }
    }
}

/// The stop modes share a kill path. Only `Interrupt` relaunches the session.
///
/// The device's request is `proto::action::StopMode`, read by the strict parse
/// of the signed bytes, and this type is the daemon's action for it. No code
/// here reads a mode from a frame body. A word this server does not recognise
/// is refused at the parse rather than treated as the stronger stop, and a
/// second, lenient reader of the same field could kill a resident nobody asked
/// to kill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StopMode {
    Interrupt,
    Stop,
}

pub fn frame(channel: &str, model_id: Option<&str>, kind: &str, body: serde_json::Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: channel.to_string(),
        model_id: model_id.map(String::from),
        seq: 0,
        ts: now_ms(),
        kind: kind.to_string(),
        content_type: "application/json".to_string(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

impl Cp {
    pub(crate) fn mcp_launch_resident_enabled(&self) -> bool {
        let test_override = {
            #[cfg(feature = "testing")]
            {
                self.test_hooks.mcp_launch_resident_override()
            }
            #[cfg(not(feature = "testing"))]
            {
                false
            }
        };
        crate::mcp::launch_resident_delegation_enabled() || test_override
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_resident_state_for_test(
        &self,
        model_id: &str,
        state: ResidentState,
    ) -> anyhow::Result<()> {
        self.registry.with(|registry| {
            let mut record = registry
                .get(model_id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("resident {model_id} is not registered"))?;
            record.state = state;
            record.state_since = proto::frame::now_ms();
            registry.insert(record)
        })
    }

    /// Claims singleton ownership and binds the daemon's adapter listener.
    /// It runs no app (see [`Cp::new_with_apps`]).
    pub fn new(cfg: CpConfig, launcher: Arc<dyn ResidentLauncher>) -> anyhow::Result<Self> {
        Self::new_with_apps(cfg, launcher, AppConfig::none())
    }

    /// Same as [`Cp::new`], running apps as `apps` configures.
    pub fn new_with_apps(
        cfg: CpConfig,
        launcher: Arc<dyn ResidentLauncher>,
        apps: AppConfig,
    ) -> anyhow::Result<Self> {
        Self::new_inner(cfg, launcher, apps, DaemonTuning::default())
    }

    #[cfg(feature = "testing")]
    pub(crate) fn new_with_tuning_for_test(
        cfg: CpConfig,
        launcher: Arc<dyn ResidentLauncher>,
        apps: AppConfig,
        tuning: DaemonTuning,
    ) -> anyhow::Result<Self> {
        Self::new_inner(cfg, launcher, apps, tuning)
    }

    fn new_inner(
        cfg: CpConfig,
        launcher: Arc<dyn ResidentLauncher>,
        apps: AppConfig,
        tuning: DaemonTuning,
    ) -> anyhow::Result<Self> {
        // The claim comes before opening shared files or unlinking the adapter
        // path. Two concurrent owners would corrupt sequence numbers and take
        // each other's shim connections.
        let singleton = Arc::new(singleton_guard(&cfg.adapter_socket)?);
        // Singleton ownership is claimed without changing the `.pid` file's
        // rollout proof. The exclusive admission lock below waits for admitted
        // one-shot commands, and no registry or lifecycle lock may be held
        // during that wait.
        let rollout_transition = crate::lockfile::exclusive(
            &crate::resident_slice::admission_lock_path(&cfg.adapter_socket),
            true,
        )?;
        // Admitted one-shot commands have finished. The pending rollout state
        // is persisted before manager configuration or registry startup, and
        // only this owner may complete it.
        let rollout_writer =
            crate::resident_slice::RolloutWriter::begin(&cfg.adapter_socket, singleton.clone());
        drop(rollout_transition);
        let cp = Self::build(
            cfg,
            launcher,
            apps,
            Some(singleton),
            None,
            tuning,
            Some(rollout_writer),
        )?;
        cp.reconcile_metadata_bindings()?;
        let shim_listener = bind_adapter_socket(&cp.cfg.adapter_socket)?;
        cp.shims.bind(shim_listener);
        cp.reconcile_owner_hard_stop_intents()?;
        cp.reconcile_native_owner_lifecycle_debts()?;
        cp.reconcile_native_cancel_settlements()?;
        cp.reconcile_retirements()?;
        // Projection writes go through the daemon's normal marker path, which
        // requires a bound listener, so a live append is never silently left
        // undelivered by a daemon that cannot serve residents. That is why
        // this runs after the bind.
        cp.reconcile_coordinator_messages()?;
        // This runs here and never in `build`, which `Cp::open` shares. A
        // one-shot command rewriting a channel file would race this daemon's
        // appends across two processes, which the per-channel lock does not
        // cover. This is also the only point where a *lowered* ceiling is
        // applied to a channel no longer written to, so a stopped resident's
        // trace is trimmed here or never.
        //
        // A failure to list the directory is logged and not fatal. The daemon
        // exists to serve residents, and refusing to start because of an
        // oversized file would be worse than the oversized file.
        if let Err(err) = cp.store.prune_oversized() {
            tracing::warn!(
                error = %err,
                "could not look for trace channels over their ceiling at startup",
            );
        }
        // The requests the reload dropped are dropped from the file too, so
        // the mirror does not keep, across restart after restart, requests
        // whose residents ended long ago.
        cp.save_pending();
        // A reboot or a crashed control plane leaves launch directories of
        // residents that are no longer running. Only a unit the launcher
        // reports as gone has its directories removed. A unit whose state
        // cannot be read keeps them.
        crate::sandbox_policy::sweep_launch_dirs_in(
            cp.launcher.private_tmp_base(),
            &cp.cfg.store_dir,
            |unit| {
                crate::launcher::validate_unit_name(unit).is_ok()
                    && cp.launcher.liveness(unit) == Liveness::Gone
            },
        );
        cp.resident_safety.begin_rollout();
        // This runs here and never in `build`, because a one-shot command must
        // not stop the operator's app. It runs on its own thread, so a deploy
        // with an app running does not delay the daemon's start by the app's
        // stop grace period.
        cp.apps.stop_all_on_start();
        Ok(cp)
    }

    /// Opens the shared registry, launcher and store state for a one-shot CLI
    /// process. It neither claims nor binds daemon resources, so it cannot
    /// `run`.
    pub fn open(cfg: CpConfig, launcher: Arc<dyn ResidentLauncher>) -> anyhow::Result<Self> {
        Self::open_with_apps(cfg, launcher, AppConfig::none())
    }

    /// Same as [`Cp::open`], running apps as `apps` configures.
    pub fn open_with_apps(
        cfg: CpConfig,
        launcher: Arc<dyn ResidentLauncher>,
        apps: AppConfig,
    ) -> anyhow::Result<Self> {
        Self::build(
            cfg,
            launcher,
            apps,
            None,
            None,
            DaemonTuning::default(),
            None,
        )
    }

    fn build(
        cfg: CpConfig,
        launcher: Arc<dyn ResidentLauncher>,
        apps: AppConfig,
        singleton: Option<Arc<FileLock>>,
        shim_listener: Option<UnixListener>,
        tuning: DaemonTuning,
        rollout_writer: Option<anyhow::Result<crate::resident_slice::RolloutWriter>>,
    ) -> anyhow::Result<Self> {
        let configured = launcher.configure_resident_slice();
        if let Err(error) = &configured {
            tracing::error!(error = %error, reason = crate::resident_slice::UNAVAILABLE_REASON, "resident safety is unavailable; control plane remains available");
        }
        let resident_safety = Arc::new(crate::resident_slice::ResidentSafety::for_control_plane(
            configured,
            &cfg.adapter_socket,
            rollout_writer,
        ));
        let store = TraceStore::open(&cfg.store_dir, cfg.trace_cap_bytes)?;
        if let Some(parent) = parent_dir(&cfg.registry_path) {
            std::fs::create_dir_all(parent)?;
        }
        let (user, home) = invoking_user()?;
        let usage = crate::usage::UsageProbeConfig::for_control_plane(&cfg, &home);
        let launch_models = Arc::new(crate::launch_models::LaunchModels::new(
            usage.clone(),
            &cfg.store_dir,
            crate::launch_models::OllamaSource::for_control_plane(),
        ));
        let found_scan = found::FoundScanConfig::for_control_plane(&home);
        let approvals = Approvals::new(&cfg);
        let registry = RegistryGate::new(cfg.registry_path.clone());
        let nonces = proto::freshness::NonceLog::open(
            &cfg.store_dir.join(NONCE_LOG_FILE_NAME),
            proto::freshness::FRESHNESS_WINDOW_MS,
        )?;
        let daemon = if singleton.is_some() {
            Some(DaemonParts::open(&cfg.store_dir, tuning)?)
        } else {
            None
        };
        let outbox = Arc::new(Outbox::new());
        let apps = {
            let units = AppUnits {
                tunel_cp_bin: tunel_cp_bin(),
                control_paths: crate::app::supervisor::app_control_paths(
                    &cfg.tunnel_socket,
                    &cfg.registry_path,
                    &cfg.store_dir,
                    &cfg.adapter_socket,
                ),
                limits: cfg.resident_limits(),
                home: home.clone(),
                store_dir: cfg.store_dir.clone(),
            };
            let outbox = outbox.clone();
            AppSupervisor::new(
                apps,
                units,
                Arc::new(move |port| outbox.queue(CpToTun::AppStopped { port })),
            )
        };
        apps.set_resident_safety(resident_safety.clone());
        #[cfg(feature = "testing")]
        let test_hooks = test_hooks::TestHooks::default();
        Ok(Self {
            self_ref: Mutex::new(std::sync::Weak::new()),
            cfg,
            launcher,
            resident_safety,
            registry,
            store,
            daemon,
            outbox,
            apps,
            trace: Trace::new(),
            disk_guard: Mutex::new(disk_guard::DiskGuard::default()),
            pending_compacts: PendingOutcomes::new(COMPACT_OUTCOME_DEADLINE),
            pending_harness_models: PendingOutcomes::new(SET_HARNESS_MODEL_DEADLINE),
            link: Link::new(),
            shutdown: Shutdown::new(),
            shims: Shims::new(shim_listener),
            approvals,
            lifecycle: Lifecycle::new(
                #[cfg(feature = "testing")]
                test_hooks.lifecycle_flock_contention_slot(),
            ),
            dispatch: Dispatch::new(nonces),
            _singleton: singleton,
            #[cfg(feature = "testing")]
            test_hooks,
            user,
            dictation_vocabulary: home.join(".config/tunel/dictation-vocabulary.txt"),
            home,
            dictation: dictation::Bridge::default(),
            held_periods: Mutex::new(HashMap::new()),
            inbound_workers: Arc::new(AtomicUsize::new(0)),
            usage: UsageState::new(
                usage,
                launch_models,
                i64::try_from(now_ms()).unwrap_or(i64::MAX),
            ),
            found_scan,
            sandbox_bin: PathBuf::from(crate::sandbox_policy::DEFAULT_SANDBOX_BIN),
            write_uploads: write_file::Uploads::default(),
        })
    }

    /// This is the only place that distinguishes the daemon from a
    /// one-shot command. Each caller supplies its own refusal wording
    /// (`NotInOneShot::saying`).
    #[cfg(feature = "testing")]
    pub(crate) fn diagnostics_for_test(&self) -> &diagnostics::Diagnostics {
        self.daemon().expect("a daemon control plane").diagnostics()
    }

    fn daemon(&self) -> Result<&DaemonParts, NotInOneShot> {
        self.daemon.as_ref().ok_or(NotInOneShot::new())
    }

    /// The admission check shared by every path that creates a resident
    /// process.
    pub(crate) fn ensure_resident_launch_allowed(&self) -> anyhow::Result<()> {
        self.resident_safety.ensure()
    }

    pub(crate) fn acquire_resident_admission(
        &self,
    ) -> anyhow::Result<crate::resident_slice::ProcessAdmission> {
        let guard = self.resident_safety.admit()?;
        #[cfg(feature = "testing")]
        {
            self.test_hooks.resource_admission();
        }
        Ok(guard)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn refuse_resident_safety_for_test(&self) {
        self.resident_safety.refuse();
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_disk_admission_for_test(
        &self,
        decision: crate::resident_slice::DiskDecision,
    ) {
        self.resident_safety
            .publish_disk(decision)
            .expect("test disk decision");
    }

    #[cfg(feature = "testing")]
    pub(crate) fn resident_safety_for_test(&self) -> Arc<crate::resident_slice::ResidentSafety> {
        self.resident_safety.clone()
    }

    pub fn resident_slice_established(&self) -> bool {
        self.resident_safety.established()
    }

    #[cfg(feature = "testing")]
    pub(crate) fn rebuild_launch_models_for_test(
        &self,
        ollama: crate::launch_models::OllamaSource,
    ) {
        self.usage
            .rebuild_launch_models(&self.cfg.store_dir, ollama);
    }

    /// The clock a usage check reads, in unix milliseconds: monotonic time
    /// added to the wall-clock reading taken when this control plane started
    /// (see `UsageState`), or the clock a test injected. Its timestamps are
    /// therefore off by however far the wall clock has been stepped since
    /// start, which is acceptable because they are used to compute a
    /// reading's age, not the time of day.
    pub(crate) fn usage_now(&self) -> i64 {
        #[cfg(feature = "testing")]
        if let Some(clock) = self.test_hooks.usage_clock() {
            return clock();
        }
        self.usage.monotonic_now()
    }

    /// Stops all daemon loops and wakes parked ones immediately.
    ///
    /// In production only the signal thread that [`run`](Self::run) installs
    /// calls it. It is how this daemon receives a `systemctl restart` during a
    /// deploy.
    pub(crate) fn shutdown(&self) {
        self.shutdown.request();
        self.outbox.wake();
        self.dictation.stop_reading();
        // The accept loop is blocked in `accept`, which no flag can
        // interrupt. One throwaway connection wakes it so it reads the flag.
        let _ = UnixStream::connect(&self.cfg.adapter_socket);
    }

    /// The registry file's identity, as far as one `stat` can tell whether
    /// another process has replaced the file since the last check.
    ///
    /// **It is `(ino, mtime_ns)`, never mtime alone and never mtime at
    /// second resolution.** Every registry write goes through
    /// `lockfile::write_replacing`, which renames a newly created file into
    /// place, so the inode changes on every write. But inode numbers are
    /// reused, and a one-shot's write that received the previous file's inode
    /// number would look unchanged. A rewrite always changes the pair.
    ///
    /// It is `None` for a registry that cannot be stat'd, which is the case
    /// for a control plane that has never registered anything. `None == None`,
    /// so no drain is triggered. The first write creates the file and changes
    /// the value from `None`.
    fn registry_stamp(&self) -> Option<(u64, i64, i64)> {
        use std::os::unix::fs::MetadataExt as _;
        let md = std::fs::metadata(&self.cfg.registry_path).ok()?;
        Some((md.ino(), md.mtime(), md.mtime_nsec()))
    }

    /// `Outbox::publish`
    /// describes the ordering invariant held across the store append and
    /// sequence assignment.
    fn publish(&self, f: Frame) -> anyhow::Result<()> {
        self.outbox.publish(&self.store, f)
    }

    fn queue(&self, msg: CpToTun) {
        self.outbox.queue(msg)
    }

    pub(crate) fn take_worker_slot(&self) -> Option<WorkerSlot> {
        self.inbound_workers
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < MAX_INBOUND_WORKERS).then_some(n + 1)
            })
            .ok()?;
        Some(WorkerSlot(self.inbound_workers.clone()))
    }

    pub(crate) fn reconcile_coordinator_messages(&self) -> anyhow::Result<()> {
        coordinator::reconcile(self)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn reconcile_coordinator_messages_at_for_test(
        &self,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        coordinator::reconcile_at(self, now_ms)
    }

    /// Returns 0 in a one-shot command, which runs no grant workers.
    #[cfg(feature = "testing")]
    pub(crate) fn grant_worker_claim_count_for_test(&self) -> usize {
        self.daemon()
            .map_or(0, |daemon| daemon.grants().worker_claims())
    }

    /// Queues a push notification in the capped outbox. `Some(model_id)`
    /// targets the devices opted into that session, and `None` reports a
    /// server-wide failure to every device. It is a thin wrapper for the
    /// production call sites, for the same reason `publish` and `queue` stay
    /// on `Cp` rather than every caller using `self.outbox` directly. The
    /// implementation is in `trace.rs`.
    fn notify(&self, model_id: Option<&str>, kind: proto::push::PushKind) {
        let name = model_id
            .and_then(|id| {
                self.registry
                    .with(|registry| Ok(registry.get(id).map(|record| record.name.clone())))
                    .ok()
                    .flatten()
            })
            .filter(|name| !name.is_empty());
        self.trace
            .notify(&self.outbox, model_id, name.as_deref(), kind);
    }

    /// Persists one harness record. The implementation is in `trace.rs`. It
    /// stays here because this file's dispatch logic and the tests call it
    /// throughout.
    ///
    /// It is for a caller that does not hold the resident's lifecycle gate,
    /// because the failure path takes the gate. A caller already holding it
    /// uses [`Cp::record_trace_claimed`], because the gate is a plain mutex:
    /// taking it a second time on one thread never returns (in a debug build
    /// the lock-order check panics instead).
    pub(crate) fn record_trace(
        &self,
        model_id: &str,
        record: serde_json::Value,
    ) -> anyhow::Result<()> {
        self.trace
            .record_trace(&self.outbox, &self.store, model_id, record, || {
                let gate = self.lifecycle.gate(model_id);
                let local = gate.lock();
                self.stop_untraced_resident(&local)
            })
            .map_err(|(error, _)| error)
    }

    /// Same as [`Cp::record_trace`], for a caller that already holds the
    /// lifecycle gate (`held`) of the resident whose trace this writes. The
    /// failure path stops the resident under that gate, taking only the
    /// lifecycle flock itself, and returns whether the stop was confirmed. A
    /// caller about to start a replacement must not start one after an
    /// unconfirmed stop.
    fn record_trace_claimed(
        &self,
        held: &LocalClaim<'_>,
        record: serde_json::Value,
    ) -> Result<(), UntracedStop> {
        let model_id = held.model_id();
        self.trace
            .record_trace(&self.outbox, &self.store, model_id, record, || {
                self.stop_untraced_resident(held)
            })
            .map_err(|(error, stopped)| {
                tracing::warn!(model_id, %error, ?stopped,
                    "a trace append failed under a held lifecycle gate");
                stopped
            })
    }

    /// Stops a resident whose trace could not be written. The caller holds
    /// the resident's lifecycle gate, and this function takes the lifecycle
    /// flock.
    fn stop_untraced_resident(&self, held: &LocalClaim<'_>) -> UntracedStop {
        let model_id = held.model_id();
        let claim = match held.flock(&self.cfg.store_dir) {
            Ok(claim) => claim,
            Err(err) => {
                tracing::error!(model_id, error = %err, "an untraced resident's lifecycle claim could not be acquired");
                return UntracedStop::Unconfirmed;
            }
        };
        let rec = match self
            .registry
            .with(|registry| Ok(registry.get(model_id).cloned()))
        {
            Ok(Some(rec)) => rec,
            Ok(None) => return UntracedStop::Unconfirmed,
            Err(err) => {
                tracing::error!(model_id, error = %err, "an untraced resident could not be read");
                return UntracedStop::Unconfirmed;
            }
        };
        if rec.execution.kind != proto::payload::ExecutionKind::Independent {
            tracing::error!(
                model_id,
                "refusing to stop an independent owner on behalf of an untraced native child"
            );
            return UntracedStop::Unconfirmed;
        }
        match self.stop_unit(&rec.unit) {
            Ok(StopOutcome::Stopped | StopOutcome::NotFound) => {
                let outcome = if matches!(
                    rec.state,
                    ResidentState::HandingOff | ResidentState::HandedOff
                ) {
                    crate::native::NativeOwnerLifecycleOutcome::HandedOff
                } else {
                    crate::native::NativeOwnerLifecycleOutcome::Failed
                };
                match self.apply_confirmed_owner_outcome(
                    &claim,
                    &lifecycle::Event::KillConfirmed,
                    outcome,
                ) {
                    Ok(_) => UntracedStop::Confirmed,
                    Err(err) => {
                        tracing::error!(model_id, unit = %rec.unit, error = %err,
                            "an untraced resident stopped but its registry/native outcome could not be recorded");
                        UntracedStop::Unconfirmed
                    }
                }
            }
            Ok(StopOutcome::Failed(why)) => {
                tracing::error!(
                    model_id,
                    unit = %rec.unit,
                    reason = %why,
                    "an untraced resident could not be confirmed stopped; the registry still shows it running"
                );
                UntracedStop::Unconfirmed
            }
            Err(err) => {
                tracing::error!(
                    model_id,
                    unit = %rec.unit,
                    error = %err,
                    "an untraced resident could not be confirmed stopped; the registry still shows it running"
                );
                UntracedStop::Unconfirmed
            }
        }
    }

    /// Writes durable trace without queuing live deliveries. Tests of history
    /// selection use it, so an unrelated socket does not have to drain
    /// megabytes before the request under test can be answered.
    #[cfg(feature = "testing")]
    pub(crate) fn record_trace_silently_for_test(
        &self,
        model_id: &str,
        record: serde_json::Value,
    ) -> anyhow::Result<()> {
        let channel = format!("trace/{model_id}");
        self.outbox
            .append_silently(
                &self.store,
                frame(&channel, Some(model_id), "trace", record),
            )
            .map(|_| ())
    }

    fn on_native_event(
        &self,
        owner_id: &str,
        envelope: crate::native::NativeEventEnvelope,
        epoch: Option<u64>,
    ) -> anyhow::Result<()> {
        match &envelope.event {
            crate::native::NativeEventKind::Child { .. } => {
                self.on_native_child(owner_id, &envelope, epoch)
            }
            crate::native::NativeEventKind::Record { .. } => {
                self.on_native_record(owner_id, &envelope, epoch)
            }
        }
    }

    /// Persists a bookkeeping record written by the control plane (for
    /// example a transition's pending lifecycle mark, which `drain_owed`
    /// appends from the registry) without `record_trace`'s escalation to a
    /// kill on failure. See `Trace::record_marker`.
    pub(crate) fn record_marker(
        &self,
        model_id: &str,
        record: serde_json::Value,
    ) -> anyhow::Result<()> {
        // `TraceStore`'s per-process sequence cache depends on one writer per
        // channel, and every *production* caller of this function guarantees
        // it by construction. Pending lifecycle marks come through
        // `drain_owed`, the ordered Codex turn boundary through the
        // authenticated adapter listener's `TurnCompleted` arm, and the other
        // bookkeeping projections through daemon-owned paths too. Each is
        // reachable only on the daemon built with `Cp::new`, whose adapter
        // listener is bound. A `Cp::open` handle (every one-shot CLI command,
        // including `handoff` and `resume`) never calls this function. See
        // `bin/tunel-cp.rs` and the test
        // `a_one_shot_handle_never_appends_to_any_trace_channel` in
        // `tests/import_on_resume.rs`, which checks the CLI side against a
        // session that has keyboard messages waiting to be imported. This
        // assertion checks the daemon side: a future call from code reachable
        // on an unbound `Cp` fails loudly in a debug build instead of silently
        // reintroducing the sequence-number collision.
        debug_assert!(
            self.shims.is_bound(),
            "record_marker called on a Cp with no bound adapter listener -- \
             a one-shot process, which cannot deliver this marker live and \
             cannot be trusted not to collide with the daemon's own sequence \
             cache for this channel"
        );
        self.trace
            .record_marker(&self.outbox, &self.store, model_id, record)
    }

    /// The last map stays in
    /// the store for later subscribers, and an identical frame would only
    /// cause a redraw.
    pub(crate) fn publish_models_if_changed(&self, map: Activity) -> anyhow::Result<bool> {
        self.trace
            .publish_models_if_changed(&self.outbox, &self.store, map)
    }

    /// Makes the next map publish even if unchanged, for a new link whose
    /// `tunneld` holds no earlier map. It is `pub(crate)` because `link.rs`'s
    /// redial loop calls it on every new connection.
    pub(crate) fn forget_published_models(&self) {
        self.trace.forget_published_models();
    }

    /// Publishes the activity map at once rather than at the next heartbeat
    /// tick, for a change the phone should not wait up to a whole interval
    /// for: a request added to or removed from a resident's row.
    pub(crate) fn publish_models_now(&self) {
        let counts = self.approvals.pending_approval_counts();
        self.trace
            .publish_models_now(&self.outbox, &self.store, &self.registry, &counts);
    }

    /// Reads the whole activity projection in one registry transaction, then
    /// builds and serializes the direct answer after that transaction has
    /// returned. Paging must not mix rows and a generation from two reads, and
    /// queuing while the registry is locked would let a slow link delay every
    /// lifecycle writer.
    pub(crate) fn finished_children_answer(
        &self,
        request: proto::payload::FinishedChildrenRequest,
    ) -> anyhow::Result<proto::payload::FinishedChildrenAnswer> {
        let rows = self
            .registry
            .with(|registry| Ok(registry.finished_children_rows()))?;
        #[cfg(feature = "testing")]
        self.test_hooks.finished_children_after_snapshot();
        Ok(crate::finished_children::answer(&rows, request))
    }

    /// The number of running inbound workers, which a test waits on after
    /// passing the daemon a message directly (see
    /// `testing::wait_for_inbound_workers`).
    #[cfg(feature = "testing")]
    pub(crate) fn inbound_workers_for_test(&self) -> usize {
        self.inbound_workers.load(Ordering::SeqCst)
    }

    /// Each record's state and whether its shim is connected, for a failing
    /// test's report. Returns `None` when another transaction holds the
    /// registry, because the report must never wait behind a lock the test may
    /// be holding.
    #[cfg(feature = "testing")]
    pub(crate) fn resident_rows_for_test(&self) -> Option<Vec<(String, ResidentState, bool)>> {
        let rows = self.registry.try_with(|registry| {
            Ok(registry
                .list()
                .iter()
                .map(|r| (r.model_id.clone(), r.state))
                .collect::<Vec<_>>())
        });
        let rows = rows.ok().flatten()?;
        Some(
            rows.into_iter()
                .map(|(id, state)| {
                    let connected = self.shims.is_connected(&id);
                    (id, state, connected)
                })
                .collect(),
        )
    }

    /// Delivers one inbound message as if it had just arrived over the link,
    /// for a test that drives the control plane without a real tunnel.
    #[cfg(feature = "testing")]
    pub(crate) fn deliver_inbound(self: &Arc<Self>, msg: TunToCp) -> anyhow::Result<()> {
        commands::dispatch(self, msg)
    }

    /// Registers a shim connection directly, without a real resident behind
    /// it, for a test that wants to drive one by hand.
    #[cfg(feature = "testing")]
    pub(crate) fn connect_shim(&self, model_id: &str) -> UnixStream {
        let (mine, theirs) = UnixStream::pair().expect("socket pair");
        self.shims.register(model_id, mine);
        theirs
    }

    #[cfg(feature = "testing")]
    pub(crate) fn deliver_registered_shim_message(
        self: &Arc<Self>,
        msg: ShimToCp,
    ) -> anyhow::Result<()> {
        let model_id = msg.model_id().to_owned();
        let epoch = self
            .shims
            .current_epoch(&model_id)
            .ok_or_else(|| anyhow::anyhow!("no registered shim for {model_id}"))?;
        self.on_shim_message(msg, Some(epoch), false)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn deliver_shim_message_at_epoch_for_test(
        self: &Arc<Self>,
        msg: ShimToCp,
        epoch: u64,
    ) -> anyhow::Result<()> {
        self.on_shim_message(msg, Some(epoch), false)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn shim_epoch_for_test(&self, model_id: &str) -> Option<u64> {
        self.shims.current_epoch(model_id)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn install_self_ref_for_test(self: &Arc<Self>) {
        *self.self_ref.lock().expect("self reference") = Arc::downgrade(self);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn resident_record_for_test(
        &self,
        model_id: &str,
    ) -> anyhow::Result<Option<crate::registry::ResidentRecord>> {
        self.registry
            .with(|registry| Ok(registry.get(model_id).cloned()))
    }

    #[cfg(feature = "testing")]
    pub(crate) fn drop_shim_for_test(&self, model_id: &str) -> bool {
        self.shims.drop_if_current(model_id, None)
    }

    /// A shim connection whose writes time out after `write_timeout`, for a
    /// test of a harness that has stopped reading its socket. Every shim a
    /// resident registers has the same kind of timeout, only longer
    /// (`SHIM_WRITE_TIMEOUT`, set in `serve_shim` in `shims.rs`).
    #[cfg(feature = "testing")]
    pub(crate) fn connect_stalled_shim(
        &self,
        model_id: &str,
        write_timeout: Duration,
    ) -> UnixStream {
        let theirs = self.connect_shim(model_id);
        self.shims
            .set_write_timeout_for_test(model_id, write_timeout);
        theirs
    }

    /// The match has no catch-all arm, so adding a third harness fails to
    /// compile here until it has an arm. A `_` arm would silently start Claude
    /// for a new harness.
    pub(crate) fn harness_bin(&self, harness: Harness) -> &str {
        match harness {
            Harness::ClaudeCode => &self.cfg.claude_bin,
            Harness::Codex => &self.cfg.codex_bin,
        }
    }

    /// Lists the directories inside a device-supplied path, with the number
    /// of residents working in each.
    pub(crate) fn list_dir(
        &self,
        requested: &str,
    ) -> Result<Listing, (&'static str, anyhow::Error)> {
        use proto::payload::browse_refusal as reason;
        let unreadable = |error: anyhow::Error| {
            let word = if error
                .chain()
                .any(|cause| cause.is::<crate::browse::OutsideRoot>())
            {
                reason::OUTSIDE
            } else {
                reason::UNREADABLE
            };
            (word, error)
        };
        let root = self.cfg.browse_root.as_deref().ok_or_else(|| {
            (
                reason::NOT_SET_UP,
                anyhow::anyhow!("no browsable root is configured on this server"),
            )
        })?;
        let path = crate::browse::resolve_within(root, requested).map_err(unreadable)?;
        if !path.is_dir() {
            let word = if !path.exists() {
                reason::MISSING
            } else {
                reason::NOT_A_FOLDER
            };
            return Err((
                word,
                anyhow::anyhow!("{} is not a directory", path.display()),
            ));
        }
        // The launch resolver is the only containment check, so browsing and
        // launching agree on what is inside the root.
        let names = crate::browse::read_dir_names(root, &path).map_err(unreadable)?;
        let live = self
            .registry
            .with(|registry| {
                Ok(registry
                    .list()
                    .into_iter()
                    .filter(|r| {
                        r.execution.kind == proto::payload::ExecutionKind::Independent
                            && !matches!(r.state, ResidentState::Stopped | ResidentState::HandedOff)
                    })
                    .map(|r| r.dir.clone())
                    .collect::<Vec<_>>())
            })
            .map_err(unreadable)?;
        let entries = names
            .into_iter()
            .map(|name| {
                let child = path.join(&name);
                let modified = std::fs::metadata(&child)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                // Canonical paths match the registry's, so symlink paths to the
                // same directory share one displayed count. The launch performs
                // the authoritative check.
                let counted = child.canonicalize().unwrap_or_else(|_| child.clone());
                BrowseEntry {
                    sessions: live.iter().filter(|d| **d == counted).count(),
                    modified,
                    name,
                }
            })
            .collect();
        let canonical_root = root
            .canonicalize()
            .map_err(|error| unreadable(error.into()))?;
        let parent = if path == canonical_root {
            None
        } else {
            path.parent().map(Path::to_path_buf)
        };
        // This directory is counted from the same canonical set as its
        // children.
        let here_sessions = live.iter().filter(|d| **d == path).count();
        // Resolved paths that are not UTF-8 are refused before the JSON is
        // built. A UTF-8 symlink name can resolve to a target that is not.
        for candidate in std::iter::once(&path)
            .chain(parent.iter())
            .chain(std::iter::once(&canonical_root))
        {
            if candidate.to_str().is_none() {
                return Err(unreadable(anyhow::anyhow!(
                    "{} is not valid UTF-8 and cannot be listed",
                    candidate.to_string_lossy()
                )));
            }
        }
        Ok(Listing {
            path,
            parent,
            root: canonical_root,
            entries,
            here_sessions,
        })
    }

    /// The socket a file to preview is handed over on, when this server
    /// previews anything at all.
    pub(crate) fn preview_socket(&self) -> Option<PathBuf> {
        self.cfg.preview_socket.clone()
    }

    /// Resolves a conversation's file root without trusting a native child's
    /// copied `dir` or reported cwd. A native child gets local file access
    /// only when its scope is `OwnerUnit` and its capabilities allow it, and
    /// the root is then the verified owner's workspace. `Remote` and `Unknown`
    /// scopes are refused.
    pub(crate) fn session_file_root(&self, model_id: &str) -> anyhow::Result<SessionFileRoot> {
        let record = self.registry.with(|registry| {
            registry
                .get(model_id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("this server holds no session called {model_id}"))
        })?;
        if record.execution.kind != proto::payload::ExecutionKind::Native {
            return Ok(SessionFileRoot {
                root: record.dir,
                native: None,
            });
        }

        let scope = record
            .execution
            .scope
            .ok_or_else(|| anyhow::anyhow!("native execution scope is unknown"))?;
        if scope != proto::payload::NativeExecutionScope::OwnerUnit {
            anyhow::bail!("native file access is unsupported for {scope:?} execution");
        }
        let capabilities = record
            .execution
            .native_capabilities
            .filter(|capabilities| capabilities.file_root)
            .ok_or_else(|| anyhow::anyhow!("unsupported: native file root is not measured"))?;
        let binding = record
            .execution
            .native_binding
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("native identity is unavailable"))?;
        let key = crate::native::NativeKey {
            execution_owner_id: record.execution.execution_owner_id.clone(),
            harness_session_id: binding.harness_session_id.clone(),
            native_agent_id: binding.native_agent_id.clone(),
        };
        let natives = self
            .daemon()
            .map_err(|not| not.saying("native store is unavailable"))?
            .natives();
        let (admission, native) = natives
            .lock()
            .map_err(|_| anyhow::anyhow!("native store lock poisoned"))?
            .lookup(&key);
        if admission != crate::native::NativeStoreOutcome::Allowed
            || !native.is_some_and(|native| {
                native.model_id == model_id
                    && native.generation == record.execution.native_generation
                    && native.scope == scope
                    && native.capabilities == capabilities
            })
        {
            anyhow::bail!("native file authority is stale or unavailable");
        }

        // The registry is read again after the native store. The policy used
        // below must describe the same native identity as that store snapshot,
        // and no registry transaction may hold the store lock inside it.
        let (candidate, policy) = self.registry.with(|registry| {
            let current = registry
                .get(model_id)
                .ok_or_else(|| anyhow::anyhow!("native resident is no longer registered"))?;
            if current.execution.kind != proto::payload::ExecutionKind::Native
                || current.origin != proto::payload::ResidentOrigin::Native
                || current.execution.execution_owner_id != record.execution.execution_owner_id
                || current.execution.native_binding != record.execution.native_binding
                || current.execution.native_generation != record.execution.native_generation
                || current.execution.scope != Some(scope)
                || current.execution.native_capabilities != Some(capabilities)
            {
                anyhow::bail!("native file authority is stale or unavailable");
            }
            let owner = registry
                .get(&record.execution.execution_owner_id)
                .ok_or_else(|| anyhow::anyhow!("native execution owner is unavailable"))?;
            if owner.execution.kind != proto::payload::ExecutionKind::Independent
                || owner.execution.execution_owner_id != owner.model_id
                || !owner.execution.authority.can_delegate()
            {
                anyhow::bail!("native execution owner has no verified effective authority");
            }
            let policy = owner
                .execution
                .authority
                .effective
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("native execution owner authority is unknown"))?;
            if policy.effective_roots().is_none() {
                anyhow::bail!("native execution owner authority is unknown");
            }
            Ok((owner.dir.clone(), policy.clone()))
        })?;
        let root = std::fs::canonicalize(&candidate)?;
        let roots = policy
            .effective_roots()
            .ok_or_else(|| anyhow::anyhow!("native execution owner authority is unknown"))?;
        if !roots.iter().any(|effective| root.starts_with(effective))
            || !matches!(
                policy.classify_root(&root)?,
                crate::grant::PathClassification::AlreadyAuthorized
            )
        {
            anyhow::bail!("native execution owner workspace is outside effective authority");
        }
        Ok(SessionFileRoot {
            root,
            native: Some(proto::payload::NativeFileMetadata {
                execution_owner_id: record.execution.execution_owner_id,
                scope,
            }),
        })
    }

    pub(crate) fn native_file_metadata(
        &self,
        model_id: &str,
    ) -> anyhow::Result<Option<proto::payload::NativeFileMetadata>> {
        self.registry.with(|registry| {
            Ok(registry.get(model_id).and_then(|record| {
                (record.execution.kind == proto::payload::ExecutionKind::Native).then(|| {
                    proto::payload::NativeFileMetadata {
                        execution_owner_id: record.execution.execution_owner_id.clone(),
                        scope: record
                            .execution
                            .scope
                            .unwrap_or(proto::payload::NativeExecutionScope::Unknown),
                    }
                })
            }))
        })
    }

    /// Returns the recorded state without checking process liveness.
    pub fn registry_state(&self, model_id: &str) -> Option<ResidentState> {
        self.registry
            .with(|registry| Ok(registry.get(model_id).map(|r| r.state)))
            .ok()
            .flatten()
    }

    /// The whole record, for a caller that needs more of it than the state.
    pub fn record(&self, model_id: &str) -> Option<ResidentRecord> {
        self.registry
            .with(|registry| Ok(registry.get(model_id).cloned()))
            .ok()
            .flatten()
    }

    /// Stops `unit` through the launcher and, once the launcher confirms it
    /// is gone, removes the directories created for its launches (their
    /// private tmp and policy). Every resident stop goes through here, so the
    /// directories are removed exactly on a confirmed stop. An unconfirmed
    /// stop leaves them for the process that may still use them.
    pub(crate) fn stop_unit(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        let stopped = self.launcher.stop(unit);
        if let Ok(StopOutcome::Stopped | StopOutcome::NotFound) = &stopped {
            crate::sandbox_policy::remove_unit_launch_dirs_in(
                self.launcher.private_tmp_base(),
                &self.cfg.store_dir,
                unit,
                None,
            );
        }
        stopped
    }

    #[cfg(feature = "testing")]
    pub(crate) fn with_stop_gate_for_test<T>(&self, model_id: &str, body: impl FnOnce() -> T) -> T {
        let gate = self.lifecycle.gate(model_id);
        let _local = gate.lock();
        body()
    }

    /// Returns the order in which a bulk removal visits `model_ids`, as
    /// indices into the slice: deepest ancestry first, ties in request order,
    /// read from one registry snapshot. A descendant is always deeper than its
    /// ancestor, so every child named in the request is visited before its
    /// parent.
    pub(crate) fn removal_order(&self, model_ids: &[String]) -> anyhow::Result<Vec<usize>> {
        let parents = self.registry.with(|registry| {
            Ok(registry
                .list()
                .into_iter()
                .map(|record| (record.model_id.clone(), record.parent_id.clone()))
                .collect::<HashMap<_, _>>())
        })?;
        Ok(removal_order_from(&parents, model_ids))
    }

    /// Follows appended trace bytes by file offset, so each poll reads only new
    /// bytes rather than the whole store, and a concurrent writer does no
    /// harm.
    pub fn tail(&self, model_id: &str) -> anyhow::Result<()> {
        let channel = format!("trace/{model_id}");
        let path = self.store.channel_path(&channel);
        let mut offset: u64 = 0;
        // A partial final record is kept until its newline arrives.
        let mut pending = String::new();
        loop {
            match std::fs::File::open(&path) {
                Ok(mut f) => {
                    // The store evicts by rewriting a channel's file without its
                    // oldest records, so this file can be shorter than on the
                    // last pass. Seeking to a stored offset past its end reads
                    // nothing forever, so the output would stop at the first
                    // eviction and never resume. Reading restarts from the top
                    // instead. The records in between were already printed, and
                    // the records repeated after a shrink are at most what the
                    // channel now holds.
                    if f.metadata()?.len() < offset {
                        offset = 0;
                        pending.clear();
                    }
                    f.seek(SeekFrom::Start(offset))?;
                    let mut chunk = String::new();
                    let n = f.read_to_string(&mut chunk)? as u64;
                    if n > 0 {
                        pending.push_str(&chunk);
                        offset += n;
                        if let Some(last_nl) = pending.rfind('\n') {
                            let (complete, rest) = pending.split_at(last_nl + 1);
                            for line in complete.lines() {
                                let Ok(parsed) = serde_json::from_str::<Frame>(line) else {
                                    continue;
                                };
                                if parsed.channel != channel {
                                    continue;
                                }
                                println!(
                                    "{}",
                                    serde_json::to_string(
                                        &parsed.body.unwrap_or(serde_json::Value::Null)
                                    )?
                                );
                            }
                            pending = rest.to_string();
                        }
                    }
                }
                // A resident with no trace yet has no channel file. The loop
                // waits for one instead of treating its absence as an error.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// The number of trace reads this control plane's store has served, any of
    /// which may parse a whole channel. The store is private to this module,
    /// so a test asserting that a lifecycle path performed none reads it
    /// through here (see `TraceStore::range_reads`).
    #[cfg(feature = "testing")]
    pub(crate) fn trace_range_reads(&self) -> u64 {
        self.store.range_reads()
    }

    #[cfg(feature = "testing")]
    pub(crate) fn fail_trace_appends_for_test(&self, model_id: &str) {
        self.store
            .fail_appends_for_test(&format!("trace/{model_id}"));
    }

    /// The close
    /// handler runs on the adapter thread and takes the model's gate, so a
    /// test that needs that handler to have finished waits on this rather
    /// than on a sleep (see `shims::accept`).
    #[cfg(feature = "testing")]
    pub(crate) fn shim_is_connected(&self, model_id: &str) -> bool {
        self.shims.is_connected(model_id)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_session(&self, model_id: &str, sid: &str) -> anyhow::Result<()> {
        self.registry
            .with(|registry| registry.set_session_id(model_id, sid))
    }

    /// Runs the adapter accept loop on the calling thread, for a test that
    /// needs the real listener a resident's shim connects to. It does nothing
    /// on a control plane opened through `Cp::open`, which binds no listener
    /// (see `shims::accept`).
    #[cfg(feature = "testing")]
    pub(crate) fn serve_adapter(self: Arc<Self>) -> anyhow::Result<()> {
        shims::accept(&self);
        Ok(())
    }

    /// Returns the models a resident reported it offers, or `None` when it has
    /// reported none. A switch is checked against this list before any
    /// harness is contacted.
    pub(crate) fn offered_harness_models(&self, model_id: &str) -> Option<Vec<String>> {
        self.trace.offered_harness_models(model_id)
    }

    pub(crate) fn send_to_resident(&self, model_id: &str, text: &str) -> anyhow::Result<()> {
        let msg = crate::adapter::CpToShim::UserMessage {
            text: text.to_string(),
        };
        match self.shims.send(model_id, &msg) {
            ShimWrite::Sent => Ok(()),
            ShimWrite::NotConnected => Err(anyhow::anyhow!(CHAT_NOT_CONNECTED)),
            ShimWrite::Failed(err) => Err(err),
        }
    }

    /// Redials until shutdown, so a `tunneld` restart cannot permanently cut
    /// the path that carries the heartbeat and stop control, and drains the
    /// queued work when the daemon is asked to stop.
    ///
    /// **The signal handler is installed here** rather than by the binary,
    /// because only here does the `Arc<Cp>` that a shutdown must be requested
    /// on exist: `run` consumes the `Cp` it was given.
    ///
    /// **The link loop runs on its own thread, and this thread waits for the
    /// signal.** The reverse cannot work: `link::serve` blocks reading a
    /// connected `tunneld`, and no flag interrupts a blocking read. A `run`
    /// that waited on the link loop would respond to a restart only once
    /// `tunneld` also stopped, and a `systemctl --user restart tunel-cp` alone
    /// would wait out systemd's whole stop timeout before being killed. A link
    /// loop that ends by itself still ends the daemon: the guard beside it
    /// wakes this thread, whether the loop returned or panicked.
    ///
    /// The worst-case time this wait adds to a restart: the current
    /// reconciliation pass (a launcher probe per record, each limited by the
    /// launcher's own deadline), then one file rewrite per channel in the
    /// eviction queue, each limited by `trace_cap_bytes`. Neither unit sets
    /// `TimeoutStopSec`, so systemd's default of 90 seconds limits all of it,
    /// and a second SIGTERM ends the process at once: the handler is one-shot
    /// (`SA_RESETHAND`), so the second delivery meets the default
    /// disposition.
    pub fn run(self) -> anyhow::Result<()> {
        if !self.shims.is_bound() {
            anyhow::bail!(
                "this Cp was opened for a one-shot command; it holds no adapter listener to \
                 serve — construct it with `Cp::new` to run the daemon"
            );
        }
        let me = Arc::new(self);
        *me.self_ref.lock().expect("self reference") = Arc::downgrade(&me);
        me.recover_spawn_operations();
        me.recover_write_grants();
        let loops = me.spawn_loops();
        let stop = install_stop_signals()?;

        let link_ended = Arc::new(AtomicBool::new(false));
        let dialler = me.clone();
        let ended = link_ended.clone();
        std::thread::Builder::new()
            .name("tunnel-link".to_string())
            .spawn(move || {
                let _wake = WakeOnDrop(ended);
                link::dial_loop(&dialler);
            })?;

        wait_for_stop_signal(stop);
        // Read before the shutdown below sets the flag. Afterwards, a link loop
        // that stopped because of the shutdown and one that stopped by itself
        // cannot be told apart.
        let ended_on_its_own = link_ended.load(Ordering::SeqCst) && !me.shutdown.stopping();

        me.shutdown();
        for handle in loops {
            let _ = handle.join();
        }
        // After the loops, not before. The heartbeat appends to `control`, so
        // closing the store while it still ran would leave the eviction that
        // `close` exists to finish waiting behind the join.
        me.store.close();

        if ended_on_its_own {
            anyhow::bail!("the tunnel link loop ended; the control plane cannot serve without it");
        }
        Ok(())
    }

    /// Starts everything a running daemon holds besides its link: the adapter
    /// accept loop, the heartbeat, and reconciliation.
    ///
    /// It is separate from [`run`](Self::run) so a test can start exactly what
    /// production starts, including the reconciliation loop's immediate first
    /// pass, which writes the pending marks of processes that have since
    /// exited, while keeping the handle it needs to shut them down.
    ///
    /// The accept loop is not returned: it blocks in `listener.incoming()` and
    /// is never joined.
    fn spawn_loops(self: &Arc<Self>) -> Vec<std::thread::JoinHandle<()>> {
        let accepter = self.clone();
        std::thread::spawn(move || shims::accept(&accepter));
        let beater = self.clone();
        let beat = std::thread::spawn(move || beater.beat());
        // Inherited intents are reconciled by this loop's own first pass, not
        // before the accept loop starts. That pass probes the launcher once per
        // record, and running it first would keep every resident's connection
        // waiting for as long as an unresponsive manager took to answer.
        let reconciler = self.clone();
        let reconcile = std::thread::spawn(move || reconciler.reconcile_loop());
        let dictation = self.clone();
        let dictation = std::thread::spawn(move || dictation::dial_loop(&dictation));
        let disk = self.clone();
        let disk = std::thread::spawn(move || disk.disk_loop());
        vec![beat, reconcile, dictation, disk]
    }

    /// Starts the daemon's own loops on a control plane a test still holds, so
    /// the test can check the effects of the immediate first reconciliation
    /// pass and then shut the loops down. Production starts the same loops
    /// through [`run`](Self::run).
    #[cfg(feature = "testing")]
    pub(crate) fn spawn_daemon_loops(self: &Arc<Self>) {
        let _ = self.spawn_loops();
    }
}

/// Which processes a caller counts as a holder of a session.
///
/// Every call site names the rule rather than taking a default, so no edit
/// can give the wider rule to a new caller without a visible change. The wide
/// variant carries the two values clause (b) needs, so it cannot be requested
/// without them.
#[derive(Debug, Clone, Copy)]
pub enum HolderRule<'a> {
    /// Clause (a) alone: only a process that names the session id.
    IdNamed,
    /// Clauses (a) and (b): also a Codex resume that names no thread at all,
    /// running in this resident's directory. [`session_in_use`] describes how
    /// that clause can be wrong, and in which direction.
    IdNamedOrUntargetedResume { harness: Harness, dir: &'a Path },
}

/// Whether a live harness holds this session's transcript.
///
/// It reads `/proc` directly rather than matching a pattern against whole
/// command lines: the file name of `argv[0]` must be the harness this control
/// plane launches, and then one of two clauses must hold. A substring match
/// over joined command lines reports "held" for a grep, an editor or a log
/// tail that only names the session, and then a session no process is
/// writing cannot be picked up.
///
/// **(a) The id is named:** the session id appears as one whole argument.
/// Every caller gets this clause, and it errs in one direction only. A
/// harness started with a hidden or rewritten command line cannot be
/// detected, so it may report "free" for a session that is held. Clause (a)
/// never reports a holder that does not exist.
///
/// **(b) A resume that names no thread, in this resident's directory:** Codex
/// only, and only for [`HolderRule::IdNamedOrUntargetedResume`]. `argv`
/// contains `resume`, no argument has the shape of a UUID, and
/// `/proc/<pid>/cwd` resolves to the resident's directory. `codex resume`
/// through its picker and `codex resume --last` put no thread id in argv,
/// which is why clause (a) cannot detect them. A Codex thread id is a UUID, as
/// measured on 24 August 2026, so an argument of that shape is taken as a named thread. A
/// named thread that is not this session's belongs to another session, and
/// clause (a) has already detected one that is.
///
/// **Clause (b) errs in the other direction: it can report a holder that
/// does not exist.** A `codex resume --last` in that directory may be on a
/// different thread, and an open picker holds nothing. So it is offered only
/// to a caller that prefers a false "in use" to a false "free" (a deletion
/// that cannot be undone), and never to one where a wrong refusal is friction
/// with no visible cause.
///
/// **What clause (b) does not detect**, listed so it is not mistaken for
/// protection: a `codex resume` started in one directory that then changed
/// directory, a picker opened on a thread of a different directory, a
/// directory renamed after the resident was launched, a Codex behind a
/// wrapper whose `argv[0]` is not the configured binary, any harness with a
/// rewritten command line, and a resume under another account, whose `cwd`
/// link this process may not be able to read. Nothing here distinguishes
/// those cases, and each can produce the wrong answer. **This narrows the
/// window for an irreversible deletion, and does not close it.**
pub fn session_in_use(session_id: &str, harness_bin: &Path, rule: HolderRule<'_>) -> bool {
    let Some(harness_name) = harness_bin.file_name() else {
        return false;
    };
    // Resolved once, before the scan. Clause (b) compares resolved paths, so a
    // working directory reached through a symlink matches the `cwd` link a
    // process reports. If the directory cannot be resolved, clause (a) is the
    // whole rule, rather than clause (b) matching everything or nothing.
    let resume_dir = match rule {
        HolderRule::IdNamedOrUntargetedResume {
            harness: Harness::Codex,
            dir,
        } => std::fs::canonicalize(dir).ok(),
        HolderRule::IdNamedOrUntargetedResume {
            harness: Harness::ClaudeCode,
            ..
        }
        | HolderRule::IdNamed => None,
    };
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        // Only the numeric entries of /proc are processes.
        if entry.file_name().to_string_lossy().parse::<u32>().is_err() {
            continue;
        }
        // A process that exits between the listing and the read is not a
        // holder, and an unreadable one proves nothing.
        let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let argv: Vec<&[u8]> = raw.split(|b| *b == 0).filter(|a| !a.is_empty()).collect();
        let Some((argv0, args)) = argv.split_first() else {
            continue;
        };
        if Path::new(OsStr::from_bytes(argv0)).file_name() != Some(harness_name) {
            continue;
        }
        // (a)
        if args.contains(&session_id.as_bytes()) {
            return true;
        }
        // (b)
        let Some(resume_dir) = resume_dir.as_deref() else {
            continue;
        };
        // This control plane runs its own Codex residents as `app-server`,
        // which resumes over JSON-RPC rather than argv. Requiring the `resume`
        // argument stops the tunnel's own resident, whose cwd is exactly this
        // directory, from counting as a second writer on every pick-up and
        // every forget.
        if !args.contains(&b"resume".as_slice()) {
            continue;
        }
        if argv.iter().any(|arg| is_uuid_shaped(arg)) {
            continue;
        }
        if std::fs::canonicalize(entry.path().join("cwd")).is_ok_and(|cwd| cwd == resume_dir) {
            return true;
        }
    }
    false
}

fn removal_order_from(
    parents: &HashMap<String, Option<String>>,
    model_ids: &[String],
) -> Vec<usize> {
    let depth = |model_id: &str| {
        let mut seen = HashSet::new();
        let mut current = model_id;
        let mut depth = 0_usize;
        while let Some(Some(parent)) = parents.get(current) {
            if !seen.insert(current) {
                break;
            }
            depth += 1;
            current = parent.as_str();
        }
        depth
    };
    let mut order = (0..model_ids.len()).collect::<Vec<_>>();
    // `sort_by_key` is stable, so equal depths keep request order.
    order.sort_by_key(|&index| std::cmp::Reverse(depth(&model_ids[index])));
    order
}

/// Whether an argument has the shape of a Codex thread id.
///
/// It checks the shape only, five hyphen-separated hexadecimal groups of
/// 8-4-4-4-12, with no version or variant test. Measurement established that a
/// Codex thread id is a UUID and that `thread.id` and `thread.sessionId` are
/// the same string on a persisted thread. It did not establish which UUID
/// version a future build generates, so a stricter test would assume more than
/// is known.
fn is_uuid_shaped(arg: &[u8]) -> bool {
    const GROUPS: [usize; 5] = [8, 4, 4, 4, 12];
    let mut groups = arg.split(|b| *b == b'-');
    for len in GROUPS {
        match groups.next() {
            Some(g) if g.len() == len && g.iter().all(u8::is_ascii_hexdigit) => {}
            _ => return false,
        }
    }
    groups.next().is_none()
}

fn parent_dir(path: &Path) -> Option<&Path> {
    path.parent().filter(|p| !p.as_os_str().is_empty())
}
