//! Owns resident launch/stop, the registry, trace storage, and the tunnel link.
//! Frames are stored before delivery, and residents are registered before
//! launch, so observed trace is durable and every launch attempt has a
//! registry-backed stop target.

mod approvals;
mod commands;
mod config;
pub(crate) mod coordinator;
pub(crate) mod dictation;
pub mod disk_guard;
pub(crate) mod found;
mod held_import;
pub(crate) mod launch_models;
pub(crate) mod link;
mod native_events;
mod native_ops;
pub(crate) mod outbox;
mod pending_outcomes;
mod process;
/// Public because the answer it returns is part of the call: three of its four
/// answers mean no record exists, and a caller has to be able to name them.
pub mod refusal;
mod registry_gate;
mod resident_ops;
mod retirement_ops;
mod shims;
mod trace;
/// Visible to the crate rather than to this module alone so that
/// `crate::testing` can re-export the record types under the `testing`
/// feature. The conformance generator is an integration test — a separate
/// crate — and generates the imported vocabulary's vectors by constructing
/// these types and serializing them, which it cannot do through a module only
/// `daemon` can name. The module stays crate-private, so nothing outside the
/// `testing` feature gains a path to it.
pub(crate) mod transcript;

use crate::adapter::ShimToCp;
pub use crate::app::supervisor::AppConfig;
use crate::app::supervisor::{AppSupervisor, AppUnits};
use crate::launcher::{LaunchSpec, Liveness, ResidentLauncher, StopOutcome};
use crate::lifecycle;
use crate::lockfile::{self, FileLock};
use crate::registry::{ResidentRecord, ResidentState};
use crate::store::TraceStore;
use anyhow::Context as _;
use approvals::Approvals;
pub use config::{unrecognised_config_keys, CpConfig, HEARTBEAT_MAX_MS, HEARTBEAT_MIN_MS};
#[cfg(feature = "testing")]
pub use held_import::on_mark_written;
use link::Link;
use outbox::Outbox;
use pending_outcomes::PendingOutcomes;
use process::{
    bind_adapter_socket, install_stop_signals, invoking_user, singleton_guard, tunel_cp_bin,
    wait_for_stop_signal, WakeOnDrop,
};
// A test names the cap directly; re-exported here (rather than only through
// `crate::testing`) because it is a bound on production behaviour, not a test
// affordance.
pub use outbox::OUTBOX_CAP;
use proto::frame::{now_ms, Frame, PROTO_V};
use proto::harness::Harness;
use proto::link::{CpToTun, TunToCp};
use proto::payload::{
    Activity, Heartbeat, ResidentExited, ServerPayload, HEARTBEAT, RESIDENT_EXITED,
};
use registry_gate::RegistryGate;
pub use resident_ops::{
    INDEPENDENT_DELEGATION_TREE_MEMORY_BUDGET, MAX_GLOBAL_RUNNING_RESIDENTS,
    MAX_INDEPENDENT_DELEGATION_DEPTH, MAX_INDEPENDENT_DELEGATION_TREE_RESIDENTS, MAX_QUEUED_SPAWNS,
    MAX_SPAWN_WORKERS,
};
use sha2::{Digest, Sha256};
use shims::{ShimWrite, Shims};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use trace::Trace;

/// Where the nonces of the signed commands already carried out are kept, under
/// `store_dir`.
///
/// A name rather than a config key: it is a file only this process writes, and
/// a deploy bundle carries no configuration file to name it in.
const NONCE_LOG_FILE_NAME: &str = "nonces.log";

struct LaunchOptions {
    prompt: Option<String>,
    resume: Option<String>,
    harness_model: Option<String>,
    provider: Option<proto::harness::Provider>,
    authority_generation: Option<String>,
    authority_policy: Option<crate::grant::AuthorityPolicy>,
}

/// The reason a chat ack carries when no shim is connected for the session.
/// The app draws it after "Not delivered — ", so it is a clause, not a
/// sentence.
pub(crate) const CHAT_NOT_CONNECTED: &str = "session not connected. Try again.";
/// The reason a chat ack carries when no worker was free, so nothing was
/// attempted. A clause, for the same reason.
pub(crate) const CHAT_BUSY: &str = "busy. Try again.";
/// The compact and model-switch acks' counterpart of `CHAT_NOT_CONNECTED`.
/// Those sheets draw the detail on its own, so it is a whole sentence.
pub(crate) const COMMAND_NOT_CONNECTED: &str = "Session not connected. Try again.";
/// The compact and model-switch acks' counterpart of `CHAT_BUSY`.
pub(crate) const COMMAND_BUSY: &str = "Busy. Try again.";

/// A pick-up refused because the session may still be running.
pub(crate) const PICK_UP_STOP_FIRST: &str = "Stop it first, then pick it up.";

/// What a refused launch tells the phone, which draws it after
/// "<name> not started: ".
///
/// Each is the outermost layer of the error, so `to_string` is this clause and
/// nothing else, while the cause underneath — the resolved path, the holder of
/// a name, the probe that refused — stays in the chain the log prints.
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
    /// Not "try again": the causes it covers include the server's own
    /// configuration, which a retry cannot fix.
    pub(crate) const FAILED: &str = "harness failed to start";
    /// No worker was free, so nothing was attempted.
    pub(crate) const BUSY: &str = "Busy — try again.";
    /// A provider this build does not know, or Ollama asked for with a
    /// harness other than Codex. The only provider there is runs only there.
    pub(crate) const BAD_PROVIDER: &str = "Ollama works only with Codex";
    /// The sandbox on the server is missing, older than this control plane,
    /// or could not create its namespace. Fixed at the desk, by running the
    /// installer again; never by starting the resident without it.
    pub(crate) const SANDBOX: &str =
        "The sandbox on the server is missing or out of date. Run the installer again at the desk.";
    /// A provider was named and no model with it. The harness's own default
    /// is a name the provider does not serve, so nothing is started.
    pub(crate) const NO_MODEL: &str = "no model was chosen";
}

/// A launch that started: the resident, and the row and model the launch
/// itself read, so a caller recording what was used reads them from here and
/// never reads the words again.
#[derive(Debug, Clone)]
pub(crate) struct Launched {
    pub(crate) model_id: String,
    pub(crate) row: crate::launch_models::LaunchRow,
    /// `None` when the launch named no model, a blank one included.
    pub(crate) harness_model: Option<String>,
}

/// Who a launch asked to serve the model, and which model, as the signed
/// payload named them: words, not yet checked.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct LaunchModel<'a> {
    pub(crate) provider: Option<&'a str>,
    pub(crate) harness_model: Option<&'a str>,
}

struct ResidentIdentity<'a> {
    name: Option<&'a str>,
    coordinator: bool,
    parent_id: Option<&'a str>,
    origin: proto::payload::ResidentOrigin,
    /// Who serves the model and which model, as the launch named them. Both
    /// are written onto the record at once, so every relaunch reads them.
    provider: Option<proto::harness::Provider>,
    harness_model: Option<&'a str>,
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
    /// An intent was considered and this invocation must discard any
    /// precomputed event or launcher observation.
    Handled,
    /// A matching intent was committed as an operator hard Stop. EOF's first
    /// checkpoint may still owe its eligible exit publication; later
    /// checkpoints must only discard their already-published generic event.
    GoneCommitted,
}

fn new_authority_generation() -> String {
    format!("{}-{}", now_ms(), hex::encode(rand::random::<[u8; 16]>()))
}

/// Bounds blocking inbound workers to prevent unbounded daemon-thread exhaustion.
pub const MAX_INBOUND_WORKERS: usize = 32;

/// Bounds each history reply; callers continue from its last sequence.
pub const MAX_HISTORY_FRAMES: usize = 512;

/// Keeps serialized history envelopes below the Noise message ceiling. This
/// bounds a *page*, not a piece — see `MAX_DELIVER_BYTES` in `store.rs` for
/// the per-piece ceiling both delivery paths share.
pub const MAX_HISTORY_BYTES: usize = 48 * 1024;

/// Bounds the tail a subscribe is answered with.
///
/// Far above `MAX_HISTORY_BYTES`, and not by oversight. A range reply is one
/// `History` envelope carried inside a single Noise message and must fit in
/// one; a tail is relayed to the phone as one message per frame, so nothing
/// about a single message bounds it. What bounds it instead is how much trace
/// it is reasonable to push at a phone that has just opened a session.
///
/// Above `MAX_CHUNKED_BYTES` as well, so that the largest record the store will
/// ever send whole cannot by itself fail to fit — a budget below that would
/// leave the newest record of a channel undeliverable rather than merely large.
pub const MAX_TAIL_BYTES: usize = 2 * 1024 * 1024;

/// Bounds connection-close polling for confirmed unit death.
pub const LOST_RESIDENT_DEADLINE: Duration = Duration::from_secs(3);
const LIVENESS_POLL: Duration = Duration::from_millis(50);

/// Bounds shim connection startup, not the model's first output.
const STARTUP_DEADLINE_MS: u64 = 60_000;

/// How long a state other than `Starting` is left to the process that wrote it
/// before reconciliation will answer for it.
///
/// A kill declares its intent, runs and confirms; a recorded exit leaves a unit
/// that takes a moment to stop being visible. Both finish well inside this. A
/// launch is the only operation that needs the far longer window above, and
/// making every state wait that long only leaves a row lying for longer.
const SETTLE_DEADLINE_MS: u64 = 10_000;

/// How far before a record's own `state_since` the ceiling-kill journal read
/// begins.
///
/// The kill lands before the record that describes it: the cgroup is emptied,
/// the shim's connection closes, and only then does the control plane write
/// `Stopped`. Measured on 7 September 2026, systemd's verdict was journalled
/// at 16:56:52.574 and the record was stamped at 16:56:52.619 — 45 ms later.
/// That read survived only because `oom_journal_argv` truncates its `--since`
/// to whole seconds, which is luck rather than a margin: the same 45 ms either
/// side of a second boundary starts the window after the line it went to find.
/// A second of explicit lookback makes the ordering irrelevant.
///
/// It is bounded, and small, for the reason `oom_killed_by_journal` gives: a
/// journal entry carries no launch identity, so a window reaching back far
/// enough to cover a previous unit of the same name would hand this record
/// that one's kill.
const OOM_LOOKBACK_MS: u64 = 1_000;

/// What the operator is told about a unit that has begun stopping and has not
/// finished, in their words rather than the manager's.
///
/// Names what is actually holding it — the kill signals the whole cgroup, so a
/// unit still `deactivating` this long after is one with a process in it that
/// has not gone — rather than reporting `deactivating`, which is a systemd
/// word about a unit and says nothing a person can act on.
const SETTLING_NOTE: &str = "waiting for a child process to exit";

/// A kill runs between the declaration that precedes it and the confirmation
/// that follows, and nothing writes the record in between — so a pass that
/// answers for a record inside that window sees an unmoved generation stamp,
/// passes its own re-read, and writes a handover off as one nothing came back
/// for. The settle window is what keeps a pass out of it, and it is only
/// keeping it out while it outlasts the kill.
///
/// Only the budget in series with the declaration is counted. A shim closing
/// runs on its own thread and moves no record in either handoff state, so its
/// deadline is not part of this.
///
/// This bounds the constants and nothing else: a pass can still be delayed
/// inside the window by a registry transaction waiting on a one-shot CLI that
/// holds the file lock, which no compile-time check can reach.
const _: () = assert!(
    SETTLE_DEADLINE_MS
        > crate::launcher::STOP_DEADLINE.as_millis() as u64
            + crate::launcher::CHECK_GRACE.as_millis() as u64,
    "the settle window must outlast the kill path, or a handoff mid-kill is written off"
);

/// How long a resident waits on a person before the tunnel answers for it.
///
/// Long enough that a phone in a pocket is not a refusal; short enough that a
/// forgotten request does not hold a unit for a working day. The expiry says so
/// in words rather than denying, so a model reads it as absence and stops
/// rather than trying something else.
pub const APPROVAL_EXPIRY: Duration = Duration::from_secs(15 * 60);
/// Maximum number of durable phone-approved write-grant cards held globally.
/// Harness permission requests do not consume this separate budget.
pub const MAX_PENDING_WRITE_GRANTS: usize = 64;

#[cfg(feature = "testing")]
type GrantGateHook = std::sync::Arc<dyn Fn(&'static str) + Send + Sync>;
#[cfg(feature = "testing")]
type TestStringHook = Arc<dyn Fn(&str) + Send + Sync>;

/// How long a compact may go unanswered before the operator is told nothing
/// happened.
///
/// Generous, and measured rather than guessed. A compaction is a summarization
/// call over the whole conversation: one observed on Claude Code 2.1.251 took
/// 51 seconds, during which the harness printed nothing at all — and the shim's
/// answer cannot reach the wire until the harness prints its next line. A
/// thirty-second deadline would have expired on that compaction.
///
/// Bounded, because the case this exists for is a shim old enough not to know
/// the instruction: a deploy does not restart a running resident, and an older
/// one drops an unrecognised message at `debug` and answers nothing ever. A
/// sheet waiting forever is the control that looks like it worked.
///
/// Swept from `reconcile_loop`, never the heartbeat — the heartbeat is what the
/// phone needs answering when the user manager is unresponsive, which is
/// exactly when somebody reaches for the kill switch. So `Unanswered` arrives
/// up to one `RECONCILE_INTERVAL` after this deadline, and the phone's own
/// deadline has to exceed the sum of the two.
pub const COMPACT_OUTCOME_DEADLINE: Duration = Duration::from_secs(180);

/// How long a model switch may go unanswered before the operator is told
/// nothing happened.
///
/// The same duration as [`COMPACT_OUTCOME_DEADLINE`] and swept the same way,
/// with the app's own timeout deliberately above it. The case it exists for is
/// the same one too, and it is the likelier of the two here: a deploy does not
/// restart a running resident, and a shim that predates this instruction drops
/// it at `debug` and answers nothing ever. A sheet waiting forever is the
/// control that looks like it worked.
///
/// **The margin is thinner than the reasoning that chose it**, recorded here
/// as it is beside the compact deadline: an expiry tells the operator the
/// outcome is unknown, and the switch may still have been taken. On the
/// harness that carries the model as a parameter of a turn it has not started,
/// "taken" and "running" are already different facts, so this reports the one
/// it can see.
///
/// Swept from `reconcile_loop`, never the heartbeat — the heartbeat is what
/// the phone needs answering when the user manager is unresponsive, which is
/// exactly when somebody reaches for the kill switch. So `Unanswered` arrives
/// up to one `RECONCILE_INTERVAL` after this deadline, and the phone's own
/// deadline has to exceed the sum of the two.
pub const SET_HARNESS_MODEL_DEADLINE: Duration = Duration::from_secs(180);

/// How often records are reconciled against the launcher.
///
/// Its own cadence because it runs on its own thread: a pass costs one launcher
/// probe per record it examines, and the heartbeat the phone watches for the
/// kill switch must never wait behind those.
const RECONCILE_INTERVAL: Duration = Duration::from_secs(30);

/// How long the reconciliation thread sleeps between looks at the registry
/// file, inside its `RECONCILE_INTERVAL` park.
///
/// The sweep's cadence is unchanged; what this slices is only the *drain's*.
/// A one-shot CLI — `tunel-cp handoff` above all — kills its resident, waits
/// for it to be positively gone, and only then records under the registry lock
/// that the transition owes the trace a mark. The daemon's own drain has
/// already run by then, on the shim socket closing, and found nothing; without
/// a look at the file the mark waits out the whole interval, so the operator
/// sees the row change and reads why up to thirty seconds later.
///
/// **The honest cadence is about once per heartbeat under activity, not once
/// per one-shot.** The heartbeat folds trace activity into the registry and
/// saves on most ticks, so any resident that is speaking moves the file and
/// wakes a drain — one registry read that finds nothing owed. The drain's own
/// clearing write moves it once more, and that pass converges. That is the
/// price: a registry read at roughly the heartbeat's rate on a busy control
/// plane, against a launcher probe per record, which is what the interval
/// above exists to ration and what this deliberately does not do.
const REGISTRY_WATCH_SLICE: Duration = Duration::from_millis(250);

/// One directory offered as a place to launch.
#[derive(Debug, Clone)]
pub struct BrowseEntry {
    pub name: String,
    /// Advisory occupancy; launch rechecks it under the registry lock.
    pub sessions: usize,
    /// Directory mtime in ms since the epoch, or 0 when stat fails.
    pub modified: u64,
}

/// What one directory looks like to a device choosing where to launch.
#[derive(Debug, Clone)]
pub struct Listing {
    pub path: PathBuf,
    /// `None` at the root, which is how the app knows to offer no way up
    /// without computing containment itself.
    pub parent: Option<PathBuf>,
    /// The resolved root used to render breadcrumbs.
    pub root: PathBuf,
    pub entries: Vec<BrowseEntry>,
    /// How many residents are already working in the directory being listed
    /// itself — not one of `entries`, which counts a *child*.
    pub here_sessions: usize,
}

/// Holds a resident's row at *Stopping…* for the length of one kill.
///
/// Exists as a guard rather than as a pair of calls because the kill path
/// leaves by many routes, several of them a `?`. A mark left behind outlives
/// the stop that raised it and cannot be cleared by anything short of a
/// restart, so the release has to be the one thing a missed branch cannot
/// skip.
struct KillInFlight<'a> {
    trace: &'a Trace,
    model_id: &'a str,
}

impl<'a> KillInFlight<'a> {
    fn new(trace: &'a Trace, model_id: &'a str) -> Self {
        trace.kill_started(model_id);
        Self { trace, model_id }
    }
}

impl Drop for KillInFlight<'_> {
    fn drop(&mut self) {
        self.trace.kill_finished(self.model_id);
    }
}

/// A native command and the activation the caller observed. Input carries an
/// expected generation; control verbs may use the currently authorized one.
struct NativeDispatchRequest {
    command: crate::adapter::NativeCommand,
    requested_generation: Option<u64>,
}

pub struct Cp {
    claude_mcp_compatible: std::sync::OnceLock<bool>,
    /// Weak back-reference used only to enqueue bounded follow-up work from
    /// callbacks that intentionally receive `&Cp` rather than owning `Arc<Cp>`.
    self_ref: Mutex<std::sync::Weak<Cp>>,
    cfg: CpConfig,
    launcher: Arc<dyn ResidentLauncher>,
    resident_safety: Arc<crate::resident_slice::ResidentSafety>,
    /// The registry's own local ordering gate; see `registry_gate.rs`, which
    /// documents exactly what holding none of `Cp` does and does not buy.
    registry: RegistryGate,
    store: TraceStore,
    /// Native identity exists only in the singleton daemon; one-shot CLI
    /// processes must not hold its lock.
    native_store: Option<Mutex<crate::native::NativeStore>>,
    /// Serializes native binding changes with the registry projections that
    /// follow them. The singleton daemon is the only writer.
    native_projection_gate: Mutex<()>,
    /// Durable coordinator authorization and message state belong only to
    /// the singleton daemon; one-shot commands must not hold these locks.
    exchange_store: Option<Mutex<crate::exchange::ExchangeRegistry>>,
    message_journal: Option<Mutex<crate::message_journal::MessageJournal>>,
    /// Serializes the cross-file capacity decision before any message append.
    coordinator_admission_gate: Mutex<()>,
    retirement_store: Option<Mutex<crate::retirement::RetirementStore>>,
    /// One writer owns projection existence checks, appends, and receipts.
    message_projection_gate: Mutex<()>,
    /// Durable spawn operations exist only in the singleton daemon. One-shot
    /// CLI handles must not contend for or hold this daemon-owned file lock.
    spawn_store: Option<Mutex<crate::spawn::SpawnStore>>,
    /// Durable write-grant operations belong only to the singleton daemon;
    /// one-shot commands must not contend with a phase worker.
    grant_store: Option<Mutex<crate::grant::GrantStore>>,
    /// Operation ids currently owned by a bounded grant worker. This is a
    /// claim set, not a queue: durable phases remain the retry source.
    grant_workers: Mutex<HashSet<String>>,
    /// Orders cross-file admission (operation plus registry reservation) in
    /// this daemon. The singleton guard excludes a second production writer.
    spawn_admission: Mutex<()>,
    spawn_runtime: Mutex<resident_ops::SpawnRuntime>,
    /// Messages produced anywhere in the daemon, drained onto the tunnel link.
    /// Field, not a delegating method, per the "not a facade" rule: a test
    /// wanting its length or delivery target calls `cp.outbox` directly.
    pub(crate) outbox: Arc<Outbox>,
    /// The one app that may be running, and the opens and stops around it.
    /// See `app::supervisor`.
    pub(crate) apps: AppSupervisor,
    /// The activity map: batched trace activity and the last map published.
    /// See `trace.rs`, which documents why its own methods take the outbox,
    /// the store, the registry gate and the launcher as parameters rather
    /// than holding any of them.
    trace: Trace,
    disk_guard: Mutex<disk_guard::DiskGuard>,
    #[cfg(feature = "testing")]
    disk_inputs_override: Mutex<Option<disk_guard::DiskInputs>>,
    /// The connection to `tunneld`: its closure flag, the drain loop, and the
    /// redial loop. See `link.rs`.
    link: Link,
    /// Set once, when the daemon is asked to stop. Every loop that could
    /// otherwise outlive `run` watches it.
    shutdown: AtomicBool,
    /// Guards the `shutdown` flag's publication so a thread cannot decide to
    /// wait just after the flag was set and then sleep out its full interval.
    shutdown_wait: Mutex<()>,
    shutdown_cv: Condvar,
    /// Live shim connections and the epoch rule that keeps a stale one from
    /// retracting its replacement. See `shims.rs`.
    shims: Shims,
    /// Requests a resident is blocked on, and the mirror rule that survives a
    /// control-plane restart. See `approvals.rs`, whose own doc comment
    /// carries the invariant that used to be documented here: the pending map
    /// is private to that module, which is what turns "never held across a
    /// registry call, a socket write, a publish, or the mirror's own file
    /// lock" into a boundary rather than a comment every caller had to
    /// remember on its own.
    approvals: Approvals,
    /// Compacts asked for and not yet answered, keyed by the nonce the request
    /// carried. In memory only: a compact whose daemon restarted is a compact
    /// nobody can answer, and the phone's own deadline covers it.
    pending_compacts: PendingOutcomes<()>,
    /// Model switches asked for and not yet answered, keyed by the nonce the
    /// request carried. In memory only, and here the ephemerality is the
    /// design rather than a consequence of it: a switch replayed after an
    /// outage is the terms every later turn runs under changing while nobody
    /// was looking. The deadline turns silence into an outcome and a second tap
    /// asks again.
    pending_harness_models: PendingOutcomes<String>,
    /// One lock per model, serialising that model's stops. See `stop_gate`.
    stop_gates: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Nonces waiting on a stop that is already running, keyed by the model
    /// and the mode asked for. See `join_stop_in_flight`.
    stop_waiters: Mutex<HashMap<(String, StopMode), Vec<String>>>,
    /// Lifetime proof of exclusive daemon ownership; absent for one-shot commands.
    _singleton: Option<Arc<FileLock>>,
    #[cfg(feature = "testing")]
    grant_gate_hook: Mutex<Option<GrantGateHook>>,
    #[cfg(feature = "testing")]
    resource_admission_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(feature = "testing")]
    coordinator_faults: Mutex<HashSet<coordinator::CoordinatorFault>>,
    #[cfg(feature = "testing")]
    coordinator_projection_barrier:
        Mutex<Option<(Arc<std::sync::Barrier>, Arc<std::sync::Barrier>)>>,
    #[cfg(feature = "testing")]
    coordinator_retirement_preflight_barrier:
        Mutex<Option<(Arc<std::sync::Barrier>, Arc<std::sync::Barrier>)>>,
    #[cfg(feature = "testing")]
    retirement_admission_hook: Mutex<Option<TestStringHook>>,
    #[cfg(feature = "testing")]
    lifecycle_flock_contention_hook: Mutex<Option<TestStringHook>>,
    #[cfg(feature = "testing")]
    hard_stop_after_launcher_confirmed_hook: Mutex<Option<TestStringHook>>,
    #[cfg(feature = "testing")]
    hard_stop_after_intent_persisted_hook: Mutex<Option<TestStringHook>>,
    #[cfg(feature = "testing")]
    owner_intent_recovery_hook: Mutex<Option<TestStringHook>>,
    #[cfg(feature = "testing")]
    lost_resident_after_probe_hook: Mutex<Option<TestStringHook>>,
    #[cfg(feature = "testing")]
    lost_resident_complete_hook: Mutex<Option<TestStringHook>>,
    #[cfg(feature = "testing")]
    finished_children_after_snapshot_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(feature = "testing")]
    cancel_settlement_fail_after_append: AtomicBool,
    /// Instance-scoped opt-in for deterministic future-compatibility tests;
    /// never built into production targets.
    #[cfg(feature = "testing")]
    mcp_launch_resident_test_override: AtomicBool,
    /// The account residents run as, and its home.
    user: String,
    home: PathBuf,
    dictation_vocabulary: PathBuf,
    pub(crate) dictation: dictation::Bridge,
    last_resume: Mutex<Option<String>>,
    /// Held periods being assembled, one per model, out of the items a shim is
    /// forwarding from a resumed thread. An entry lives from the first item to
    /// the message that says the period is whole.
    ///
    /// **In memory rather than durable, and the failure that makes it right is
    /// the one it produces.** A period buffered here and lost to a daemon
    /// restart leaves the debt on the record standing, so the words are carried
    /// across on the next pick-up rather than lost. Making it durable would
    /// mean writing a second copy of a conversation to disk to protect a
    /// window measured in milliseconds, and the record already says the account
    /// is outstanding.
    ///
    /// Its size is the size of the thread's history, once per pick-up, which is
    /// the cost this route was accepted with: a harness that answers only over
    /// its own protocol can be read by the shim and by nothing else, so the
    /// whole period crosses the socket and is discarded on this side if the
    /// cursor already covers it.
    held_periods: Mutex<HashMap<String, Vec<transcript::HeldItem>>>,
    /// How many inbound frames are being carried out right now, so their
    /// concurrency is bounded. See [`MAX_INBOUND_WORKERS`].
    inbound_workers: Arc<AtomicUsize>,
    /// The signed commands a device has already had carried out here, so that
    /// none of them can be carried out twice.
    ///
    /// **This is the second of two logs and neither is optional**, exactly as
    /// the strict parse is run twice: `tunneld` checks every signed kind at the
    /// trust boundary, and the link that brings a frame here is a loopback
    /// socket with no authentication of its own. A control plane that trusted
    /// what arrived on it would be one misconfigured listener away from having
    /// no freshness check at all.
    ///
    /// Under `store_dir`, beside the trace it protects — the directory this
    /// process is already required to be able to write, and the one a
    /// reprovision takes with it.
    pub(crate) nonces: proto::freshness::NonceLog,
    /// How the usage limits are asked for: the harness binaries, the
    /// dedicated empty directory they run in, and the shared single-flight
    /// cache. Behind a lock only so a test can point it somewhere of its own.
    pub(crate) usage: Mutex<crate::usage::UsageProbeConfig>,
    /// Where found Claude Code processes are read from and where their
    /// transcripts are looked for. Behind a lock only so a test can point it
    /// somewhere of its own.
    pub(crate) found_scan: Mutex<found::FoundScanConfig>,
    /// The `tunel-sandbox` every resident is started through. Always
    /// [`crate::sandbox_policy::DEFAULT_SANDBOX_BIN`] outside tests; behind a
    /// lock only so a test can point it at a binary of its own.
    pub(crate) sandbox_bin: Mutex<PathBuf>,
    /// The devices waiting on the usage check in flight, and whether one is.
    /// See `commands::ask_usage`.
    pub(crate) usage_waiters: Mutex<Waiters<String>>,
    /// What each launch-picker row offers, the offer each last answered, and
    /// the recent models. Behind a lock only so a test can point it somewhere
    /// of its own; read through [`Cp::launch_models`].
    pub(crate) launch_models: Mutex<Arc<crate::launch_models::LaunchModels>>,
    /// The `(device, nonce)` asks waiting on Codex's launch offer, and whether
    /// the one thread that reads it is running. See `launch_models::ask`.
    pub(crate) launch_models_waiters: Mutex<Waiters<(String, String)>>,
    /// The usage check's clock: the wall clock read once at start, advanced
    /// by a monotonic `Instant` since. A deadline measured on the wall clock
    /// moves when the clock is stepped, and a step backwards would hold a
    /// silent harness for as long as the step; this one only goes forward.
    pub(crate) usage_epoch: (std::time::Instant, i64),
    /// The clock a usage check reads its deadline and cache age from, when a
    /// test has injected one.
    #[cfg(feature = "testing")]
    pub(crate) usage_clock: Mutex<Option<Arc<dyn Fn() -> i64 + Send + Sync>>>,
    /// Makes the next usage thread panic, for the test of what that leaves.
    #[cfg(feature = "testing")]
    pub(crate) usage_panic_next: AtomicBool,
}

/// Who is waiting on the one check of its kind that may be running — the
/// usage limits, or Codex's launch offer — and whether it is.
pub(crate) struct Waiters<A> {
    pub(crate) running: bool,
    pub(crate) asks: Vec<A>,
}

impl<A> Default for Waiters<A> {
    fn default() -> Self {
        Self {
            running: false,
            asks: Vec::new(),
        }
    }
}

pub(crate) struct SessionFileRoot {
    pub(crate) root: PathBuf,
    pub(crate) native: Option<proto::payload::NativeFileMetadata>,
}

/// What became of an attempt to answer a pending request.
///
/// Three outcomes rather than a `bool`, because the two failures ask the person
/// holding the phone for opposite things. `NotPending` means there is nothing
/// here to answer — the card is stale and tapping it again can never work.
/// `NotDelivered` means the request is still pending and the harness did not
/// take the answer, so a second tap is exactly the right thing to do.
///
/// `Resolved` means the request is no longer pending and the outcome is in the
/// transcript. For a decision it is as close to a receipt as this side can
/// give: the bytes went into a registered socket. For an expiry it is not, and
/// deliberately so — see [`Answered`].
///
/// An unregistered socket is `NotDelivered` for a decision, not `Resolved`. A
/// shim that is not in the map is not evidence that the harness is gone: it
/// redials, and the daemon's own connection-close handling refuses to write a
/// resident off from a dropped connection for exactly that reason. Resolving
/// there would remove the entry, so nothing would be left to expire, while a
/// live harness went on waiting on a control response nothing wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Resolved,
    NotPending,
    NotDelivered,
}

/// Who is answering a held request, which is what decides whether an answer
/// that did not reach the harness leaves it pending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answered {
    /// A person tapped a card. The entry goes back if the answer did not reach
    /// the harness — the shim may be between connections, the harness may be
    /// slow to read — so the same tap can try again, and the window still runs
    /// out if nobody ever does.
    ByDevice,
    /// The window ran out. The entry goes whatever the write did: fifteen
    /// minutes of holding is everything that was owed to it, and an entry the
    /// sweep could not deliver but kept would be found again by every later
    /// sweep, resolved again and put back again, for as long as the daemon
    /// runs. The transcript still records the expiry, because a card that
    /// vanished from the pending set without one would go on offering the
    /// operator controls that can no longer do anything.
    ByExpiry,
}

/// RAII claim on one inbound worker slot, released even during unwinding.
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
        self.cp.release_grant_worker_claim(&self.operation_id);
    }
}

/// Stop modes share a kill path; only `Interrupt` relaunches the session.
///
/// What a device asked for is `proto::action::StopMode`, read by the strict
/// parse of the signed bytes; this is what the daemon does about it. Nothing
/// here reads a mode out of a frame body: a word this server does not have is
/// refused at the parse rather than rounded up to the stronger stop, and a
/// reader that took its own lenient view of the same field would be a way back
/// to killing a resident nobody asked to kill.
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
                self.mcp_launch_resident_test_override
                    .load(Ordering::SeqCst)
            }
            #[cfg(not(feature = "testing"))]
            {
                false
            }
        };
        crate::mcp::launch_resident_delegation_enabled() || test_override
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_mcp_launch_resident_enabled_for_test(&self, enabled: bool) {
        self.mcp_launch_resident_test_override
            .store(enabled, Ordering::SeqCst);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn inject_coordinator_fault(&self, fault: coordinator::CoordinatorFault) {
        self.coordinator_faults
            .lock()
            .expect("coordinator fault set")
            .insert(fault);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn take_coordinator_fault(&self, fault: coordinator::CoordinatorFault) -> bool {
        self.coordinator_faults
            .lock()
            .expect("coordinator fault set")
            .remove(&fault)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_coordinator_projection_barrier_for_test(
        &self,
        selected: Arc<std::sync::Barrier>,
        release: Arc<std::sync::Barrier>,
    ) {
        *self
            .coordinator_projection_barrier
            .lock()
            .expect("coordinator projection barrier") = Some((selected, release));
    }

    #[cfg(feature = "testing")]
    pub(crate) fn wait_on_coordinator_projection_barrier_for_test(&self) {
        if let Some((selected, release)) = self
            .coordinator_projection_barrier
            .lock()
            .expect("coordinator projection barrier")
            .take()
        {
            selected.wait();
            release.wait();
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_coordinator_retirement_preflight_barrier_for_test(
        &self,
        selected: Arc<std::sync::Barrier>,
        release: Arc<std::sync::Barrier>,
    ) {
        *self
            .coordinator_retirement_preflight_barrier
            .lock()
            .expect("coordinator retirement preflight barrier") = Some((selected, release));
    }

    #[cfg(feature = "testing")]
    fn wait_after_retirement_capacity_preflight_for_test(&self) {
        if let Some((selected, release)) = self
            .coordinator_retirement_preflight_barrier
            .lock()
            .expect("coordinator retirement preflight barrier")
            .take()
        {
            selected.wait();
            release.wait();
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_retirement_admission_hook_for_test(&self, hook: TestStringHook) {
        *self
            .retirement_admission_hook
            .lock()
            .expect("retirement admission hook") = Some(hook);
    }

    #[cfg(feature = "testing")]
    fn pause_before_retirement_admission_for_test(&self, model_id: &str) {
        let hook = self
            .retirement_admission_hook
            .lock()
            .expect("retirement admission hook")
            .take();
        if let Some(hook) = hook {
            hook(model_id);
        }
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
    /// Opens no app: see [`Cp::new_with_apps`].
    pub fn new(cfg: CpConfig, launcher: Arc<dyn ResidentLauncher>) -> anyhow::Result<Self> {
        Self::new_with_apps(cfg, launcher, AppConfig::none())
    }

    /// [`Cp::new`], running apps as `apps` says.
    pub fn new_with_apps(
        cfg: CpConfig,
        launcher: Arc<dyn ResidentLauncher>,
        apps: AppConfig,
    ) -> anyhow::Result<Self> {
        Self::new_inner(cfg, launcher, apps, None)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn new_with_coordinator_limits_for_test(
        cfg: CpConfig,
        launcher: Arc<dyn ResidentLauncher>,
        apps: AppConfig,
        message_limits: crate::message_journal::MessageJournalLimits,
        exchange_limits: crate::exchange::ExchangeRegistryLimits,
    ) -> anyhow::Result<Self> {
        Self::new_inner(cfg, launcher, apps, Some((message_limits, exchange_limits)))
    }

    fn new_inner(
        cfg: CpConfig,
        launcher: Arc<dyn ResidentLauncher>,
        apps: AppConfig,
        coordinator_limits: Option<(
            crate::message_journal::MessageJournalLimits,
            crate::exchange::ExchangeRegistryLimits,
        )>,
    ) -> anyhow::Result<Self> {
        // Claim before opening shared files or unlinking the adapter path;
        // concurrent owners would corrupt sequences and steal shim routing.
        let singleton = Arc::new(singleton_guard(&cfg.adapter_socket)?);
        // Singleton ownership is claimed without changing its proof. Never
        // hold registry/lifecycle locks while waiting for admitted one-shots.
        let rollout_transition = crate::lockfile::exclusive(
            &crate::resident_slice::admission_lock_path(&cfg.adapter_socket),
            true,
        )?;
        // Admitted commands have resolved. Persist pending before manager
        // configuration or registry startup; only this owner may complete it.
        let rollout_writer =
            crate::resident_slice::RolloutWriter::begin(&cfg.adapter_socket, singleton.clone());
        drop(rollout_transition);
        let cp = Self::build(
            cfg,
            launcher,
            apps,
            Some(singleton),
            None,
            coordinator_limits,
            Some(rollout_writer),
        )?;
        cp.reconcile_metadata_bindings()?;
        let shim_listener = bind_adapter_socket(&cp.cfg.adapter_socket)?;
        cp.shims.bind(shim_listener);
        cp.reconcile_owner_hard_stop_intents()?;
        cp.reconcile_native_owner_lifecycle_debts()?;
        cp.reconcile_native_cancel_settlements()?;
        cp.reconcile_retirements()?;
        // Projection writes go through the daemon's normal marker funnel,
        // which requires a bound listener so a live append cannot be silently
        // stranded on a daemon that cannot serve residents.
        cp.reconcile_coordinator_messages()?;
        // Here and never in `build`, which `Cp::open` shares: a one-shot
        // command rewriting a channel file would race this daemon's appends
        // across two processes, where the per-channel lock cannot reach. This
        // is also the only moment a *lowered* ceiling is applied to a channel
        // nothing writes to any more — a stopped resident's trace comes down
        // here or not at all.
        //
        // A failure to list the directory is reported and not fatal: the
        // daemon's job is to serve residents, and refusing to start over an
        // oversized file would be a worse answer than the oversized file.
        if let Err(err) = cp.store.prune_oversized() {
            tracing::warn!(
                error = %err,
                "could not look for trace channels over their ceiling at startup",
            );
        }
        // What the reload dropped is dropped on disk too, so a mirror is not
        // carried forward across restart after restart holding requests whose
        // residents ended long ago.
        cp.save_pending();
        // A reboot or a control plane that died leaves the launch directories
        // of residents that are no longer running. Only a unit the launcher
        // positively reports gone loses its own; one whose state cannot be
        // read keeps them.
        crate::sandbox_policy::sweep_launch_dirs_in(
            cp.launcher.private_tmp_base(),
            &cp.cfg.store_dir,
            |unit| {
                crate::launcher::validate_unit_name(unit).is_ok()
                    && cp.launcher.liveness(unit) == Liveness::Gone
            },
        );
        cp.resident_safety.begin_rollout();
        // Here and never in `build`: a one-shot command must not stop the
        // operator's app. On a thread of its own, so a deploy with an app
        // running does not hold the daemon's start for the app's stop grace.
        cp.apps.stop_all_on_start();
        Ok(cp)
    }

    /// Opens shared registry/launcher/store state for a one-shot CLI process.
    /// It neither claims nor binds daemon resources, and therefore cannot `run`.
    pub fn open(cfg: CpConfig, launcher: Arc<dyn ResidentLauncher>) -> anyhow::Result<Self> {
        Self::open_with_apps(cfg, launcher, AppConfig::none())
    }

    /// [`Cp::open`], running apps as `apps` says.
    pub fn open_with_apps(
        cfg: CpConfig,
        launcher: Arc<dyn ResidentLauncher>,
        apps: AppConfig,
    ) -> anyhow::Result<Self> {
        Self::build(cfg, launcher, apps, None, None, None, None)
    }

    fn build(
        cfg: CpConfig,
        launcher: Arc<dyn ResidentLauncher>,
        apps: AppConfig,
        singleton: Option<Arc<FileLock>>,
        shim_listener: Option<UnixListener>,
        coordinator_limits: Option<(
            crate::message_journal::MessageJournalLimits,
            crate::exchange::ExchangeRegistryLimits,
        )>,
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
        let approvals = Approvals::new(&cfg, singleton.is_some());
        let registry = RegistryGate::new(cfg.registry_path.clone());
        let nonces = proto::freshness::NonceLog::open(
            &cfg.store_dir.join(NONCE_LOG_FILE_NAME),
            proto::freshness::FRESHNESS_WINDOW_MS,
        )?;
        let spawn_store = if singleton.is_some() {
            Some(Mutex::new(crate::spawn::SpawnStore::open(&cfg.store_dir)?))
        } else {
            None
        };
        let grant_store = if singleton.is_some() {
            Some(Mutex::new(crate::grant::GrantStore::open(&cfg.store_dir)?))
        } else {
            None
        };
        let native_store = if singleton.is_some() {
            Some(Mutex::new(crate::native::NativeStore::open(
                &cfg.store_dir,
            )?))
        } else {
            None
        };
        let exchange_store = if singleton.is_some() {
            let exchange = if let Some((_, limits)) = coordinator_limits {
                crate::exchange::ExchangeRegistry::open_with_limits(&cfg.store_dir, limits)?
            } else {
                crate::exchange::ExchangeRegistry::open(&cfg.store_dir)?
            };
            Some(Mutex::new(exchange))
        } else {
            None
        };
        let message_journal = if singleton.is_some() {
            let journal = if let Some((limits, _)) = coordinator_limits {
                crate::message_journal::MessageJournal::open_with_limits(&cfg.store_dir, limits)?
            } else {
                crate::message_journal::MessageJournal::open(&cfg.store_dir)?
            };
            Some(Mutex::new(journal))
        } else {
            None
        };
        let retirement_store = if singleton.is_some() {
            Some(Mutex::new(crate::retirement::RetirementStore::open(
                &cfg.store_dir,
            )?))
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
        Ok(Self {
            self_ref: Mutex::new(std::sync::Weak::new()),
            cfg,
            launcher,
            resident_safety,
            registry,
            store,
            native_store,
            native_projection_gate: Mutex::new(()),
            exchange_store,
            message_journal,
            coordinator_admission_gate: Mutex::new(()),
            retirement_store,
            message_projection_gate: Mutex::new(()),
            spawn_store,
            grant_store,
            grant_workers: Mutex::new(HashSet::new()),
            spawn_admission: Mutex::new(()),
            spawn_runtime: Mutex::new(resident_ops::SpawnRuntime::default()),
            outbox,
            apps,
            trace: Trace::new(),
            disk_guard: Mutex::new(disk_guard::DiskGuard::default()),
            #[cfg(feature = "testing")]
            disk_inputs_override: Mutex::new(None),
            pending_compacts: PendingOutcomes::new(COMPACT_OUTCOME_DEADLINE),
            pending_harness_models: PendingOutcomes::new(SET_HARNESS_MODEL_DEADLINE),
            link: Link::new(),
            shutdown: AtomicBool::new(false),
            shutdown_wait: Mutex::new(()),
            shutdown_cv: Condvar::new(),
            shims: Shims::new(shim_listener),
            approvals,
            stop_gates: Mutex::new(HashMap::new()),
            stop_waiters: Mutex::new(HashMap::new()),
            _singleton: singleton,
            #[cfg(feature = "testing")]
            grant_gate_hook: Mutex::new(None),
            #[cfg(feature = "testing")]
            resource_admission_hook: Mutex::new(None),
            #[cfg(feature = "testing")]
            coordinator_faults: Mutex::new(HashSet::new()),
            #[cfg(feature = "testing")]
            coordinator_projection_barrier: Mutex::new(None),
            #[cfg(feature = "testing")]
            coordinator_retirement_preflight_barrier: Mutex::new(None),
            #[cfg(feature = "testing")]
            retirement_admission_hook: Mutex::new(None),
            #[cfg(feature = "testing")]
            lifecycle_flock_contention_hook: Mutex::new(None),
            #[cfg(feature = "testing")]
            hard_stop_after_launcher_confirmed_hook: Mutex::new(None),
            #[cfg(feature = "testing")]
            hard_stop_after_intent_persisted_hook: Mutex::new(None),
            #[cfg(feature = "testing")]
            owner_intent_recovery_hook: Mutex::new(None),
            #[cfg(feature = "testing")]
            lost_resident_after_probe_hook: Mutex::new(None),
            #[cfg(feature = "testing")]
            lost_resident_complete_hook: Mutex::new(None),
            #[cfg(feature = "testing")]
            finished_children_after_snapshot_hook: Mutex::new(None),
            #[cfg(feature = "testing")]
            cancel_settlement_fail_after_append: AtomicBool::new(false),
            #[cfg(feature = "testing")]
            mcp_launch_resident_test_override: AtomicBool::new(false),
            claude_mcp_compatible: std::sync::OnceLock::new(),
            user,
            dictation_vocabulary: home.join(".config/tunel/dictation-vocabulary.txt"),
            home,
            dictation: dictation::Bridge::default(),
            last_resume: Mutex::new(None),
            held_periods: Mutex::new(HashMap::new()),
            inbound_workers: Arc::new(AtomicUsize::new(0)),
            nonces,
            launch_models: Mutex::new(launch_models),
            launch_models_waiters: Mutex::new(Waiters::default()),
            usage: Mutex::new(usage),
            found_scan: Mutex::new(found_scan),
            sandbox_bin: Mutex::new(PathBuf::from(crate::sandbox_policy::DEFAULT_SANDBOX_BIN)),
            usage_waiters: Mutex::new(Waiters::default()),
            usage_epoch: (
                std::time::Instant::now(),
                i64::try_from(now_ms()).unwrap_or(i64::MAX),
            ),
            #[cfg(feature = "testing")]
            usage_clock: Mutex::new(None),
            #[cfg(feature = "testing")]
            usage_panic_next: AtomicBool::new(false),
        })
    }

    /// Shared admission for every resident process-creating path.
    pub(crate) fn ensure_resident_launch_allowed(&self) -> anyhow::Result<()> {
        self.resident_safety.ensure()
    }

    pub(crate) fn acquire_resident_admission(
        &self,
    ) -> anyhow::Result<crate::resident_slice::ProcessAdmission> {
        let guard = self.resident_safety.admit()?;
        #[cfg(feature = "testing")]
        {
            let hook = self
                .resource_admission_hook
                .lock()
                .expect("resource admission hook")
                .clone();
            if let Some(hook) = hook {
                hook();
            }
        }
        Ok(guard)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_resource_admission_hook_for_test(
        &self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        *self
            .resource_admission_hook
            .lock()
            .expect("resource admission hook") = hook;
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

    /// The launch-picker rows' offers and recent models.
    pub(crate) fn launch_models(&self) -> Arc<crate::launch_models::LaunchModels> {
        self.launch_models
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    #[cfg(feature = "testing")]
    pub(crate) fn rebuild_launch_models_for_test(
        &self,
        ollama: crate::launch_models::OllamaSource,
    ) {
        let probe = self.usage.lock().expect("usage config").clone();
        let rebuilt = crate::launch_models::LaunchModels::new(probe, &self.cfg.store_dir, ollama);
        *self.launch_models.lock().expect("launch models") = Arc::new(rebuilt);
    }

    /// The clock a usage check reads, in unix milliseconds: monotonic, from
    /// the wall-clock reading taken when this control plane started (see
    /// `usage_epoch`), or the one a test injected. The readings it stamps are
    /// therefore off by however far the wall clock has been stepped since
    /// start — a reading's age, not the time of day, is what they are for.
    pub(crate) fn usage_now(&self) -> i64 {
        #[cfg(feature = "testing")]
        if let Some(clock) = self.usage_clock.lock().expect("usage clock").clone() {
            return clock();
        }
        let (start, wall_at_start) = self.usage_epoch;
        let since = i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX);
        wall_at_start.saturating_add(since)
    }

    /// Stops all daemon loops and wakes parked ones immediately.
    ///
    /// Raised by the signal thread [`run`](Self::run) installs, and by nothing
    /// else in production: it is what a `systemctl restart` becomes on this
    /// side of the deploy.
    pub(crate) fn shutdown(&self) {
        {
            // Under the same mutex a parked thread checks the flag beneath,
            // so nobody can decide to wait after this store.
            let _guard = self.shutdown_wait.lock().expect("shutdown lock");
            self.shutdown.store(true, Ordering::SeqCst);
        }
        self.shutdown_cv.notify_all();
        self.outbox.wake();
        self.dictation.stop_reading();
        // The accepter is blocked in `accept`, which no flag can interrupt:
        // one connection that goes nowhere wakes it to see the flag.
        let _ = UnixStream::connect(&self.cfg.adapter_socket);
    }

    fn stopping(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }

    /// The registry file's identity, as far as one `stat` can answer "has
    /// another process replaced this since I last looked".
    ///
    /// **`(ino, mtime_ns)`, never mtime alone and never mtime at second
    /// resolution.** Every registry write goes through
    /// `lockfile::write_replacing`, which renames a freshly created file into
    /// place, so the inode changes on every write — but inode numbers are
    /// reused, and a one-shot's write landing on the number the previous file
    /// held would read as no change at all. The two together are what a
    /// filesystem has to move for the file to have been rewritten.
    ///
    /// `None` for a registry that cannot be stat'd, which is what a control
    /// plane that has never registered anything looks like. `None == None`, so
    /// nothing is owed and nothing wakes; the first write both creates the file
    /// and moves this off `None`.
    fn registry_stamp(&self) -> Option<(u64, i64, i64)> {
        use std::os::unix::fs::MetadataExt as _;
        let md = std::fs::metadata(&self.cfg.registry_path).ok()?;
        Some((md.ino(), md.mtime(), md.mtime_nsec()))
    }

    /// Parks for `d`, or until shutdown, whichever comes first.
    fn park(&self, d: Duration) {
        let guard = self.shutdown_wait.lock().expect("shutdown lock");
        if self.shutdown.load(Ordering::SeqCst) {
            return;
        }
        let _ = self.shutdown_cv.wait_timeout(guard, d);
    }

    /// Stores before delivery; see `Outbox::publish` for the ordering
    /// invariant this holds across the store append and sequence assignment.
    fn publish(&self, f: Frame) -> anyhow::Result<()> {
        self.outbox.publish(&self.store, f)
    }

    fn queue(&self, msg: CpToTun) {
        self.outbox.queue(msg)
    }

    /// Claims an inbound worker slot, or returns `None` at capacity.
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

    #[cfg(feature = "testing")]
    pub(crate) fn grant_worker_claim_count_for_test(&self) -> usize {
        self.grant_workers.lock().expect("grant workers").len()
    }

    pub(crate) fn release_grant_worker_claim(&self, operation_id: &str) {
        self.grant_workers
            .lock()
            .expect("grant workers")
            .remove(operation_id);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_grant_gate_hook_for_test(
        &self,
        hook: std::sync::Arc<dyn Fn(&'static str) + Send + Sync>,
    ) {
        *self.grant_gate_hook.lock().expect("grant gate test hook") = Some(hook);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn grant_gate_hook_for_test(&self, point: &'static str) {
        let hook = self
            .grant_gate_hook
            .lock()
            .expect("grant gate test hook")
            .clone();
        if let Some(hook) = hook {
            hook(point);
        }
    }

    /// Queues a capped push notification. `Some(model_id)` targets devices
    /// opted into that session; `None` reports a server-wide failure to all.
    /// Thin wrapper kept for its production call sites' sake, the same reason
    /// `publish`/`queue` stay on `Cp` rather than every caller reaching for
    /// `self.outbox` by hand — see `trace.rs` for the owner this delegates to.
    fn notify(&self, model_id: Option<&str>, kind: &str) {
        self.trace.notify(&self.outbox, model_id, kind);
    }

    /// Persists one harness record. See `trace.rs`; kept here because it is
    /// called throughout this file's own dispatch logic as well as by tests.
    pub(crate) fn record_trace(
        &self,
        model_id: &str,
        record: serde_json::Value,
    ) -> anyhow::Result<()> {
        self.trace.record_trace(
            &self.outbox,
            &self.store,
            model_id,
            record,
            || {
                let gate = self.stop_gate(model_id);
                let _local = gate.lock().expect("resident lifecycle gate");
                let _lifecycle = match self.resident_lifecycle_lock(model_id) {
                    Ok(lock) => lock,
                    Err(err) => {
                        tracing::error!(model_id, error = %err, "an untraced resident's lifecycle claim could not be acquired");
                        return;
                    }
                };
                let rec = match self
                    .registry
                    .with(|registry| Ok(registry.get(model_id).cloned()))
                {
                    Ok(Some(rec)) => rec,
                    Ok(None) => return,
                    Err(err) => {
                        tracing::error!(model_id, error = %err, "an untraced resident could not be read");
                        return;
                    }
                };
                if rec.execution.kind != proto::payload::ExecutionKind::Independent {
                    tracing::error!(
                        model_id,
                        "refusing to stop an independent owner on behalf of an untraced native child"
                    );
                    return;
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
                        if let Err(err) = self.apply_confirmed_owner_outcome(
                            model_id,
                            &lifecycle::Event::KillConfirmed,
                            outcome,
                        ) {
                            tracing::error!(model_id, unit = %rec.unit, error = %err,
                                "an untraced resident stopped but its registry/native outcome could not be recorded");
                        }
                    }
                    Ok(StopOutcome::Failed(why)) => {
                        tracing::error!(
                            model_id,
                            unit = %rec.unit,
                            reason = %why,
                            "an untraced resident could not be confirmed stopped; the registry still shows it running"
                        );
                    }
                    Err(err) => {
                        tracing::error!(
                            model_id,
                            unit = %rec.unit,
                            error = %err,
                            "an untraced resident could not be confirmed stopped; the registry still shows it running"
                        );
                    }
                }
            },
        )
    }

    /// Seeds durable trace without adding live-delivery backlog. Tests whose
    /// subject is history selection use this instead of making an unrelated
    /// socket drain megabytes before the request under test can be answered.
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

    /// Persists a control-plane-authored bookkeeping record — the lifecycle
    /// marks a transition owed the trace, drained from the registry by
    /// `drain_owed` — without `record_trace`'s escalation to a kill on
    /// failure. See `Trace::record_marker`.
    pub(crate) fn record_marker(
        &self,
        model_id: &str,
        record: serde_json::Value,
    ) -> anyhow::Result<()> {
        // The one-writer-per-channel invariant `TraceStore`'s per-process
        // sequence cache depends on is structural for every *production*
        // caller of this. Lifecycle debts come through `drain_owed`; the
        // ordered Codex turn boundary comes through the authenticated adapter
        // listener's `TurnCompleted` arm; the other bookkeeping projections
        // are daemon-owned paths too. Each is reachable only on the daemon
        // built with `Cp::new`, whose adapter listener is bound. `Cp::open` —
        // every one-shot CLI command, `handoff` and `resume` included — never
        // calls this at all; see `bin/tunel-cp.rs` and
        // `tests/import_on_resume.rs`'s `a_one_shot_handle_never_appends_to_
        // any_trace_channel`, which pins the CLI side of that directly against
        // a session that really does have a keyboard's words waiting for it.
        // This assert
        // pins the daemon side: a future call added here from anywhere
        // reachable off an unbound `Cp` fails loudly in a debug build
        // instead of silently reintroducing the sequence-cache collision
        // described above.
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

    /// Publishes only changed activity maps. The durable last map still serves
    /// later subscribers, while duplicate frames would cause needless redraws.
    pub(crate) fn publish_models_if_changed(&self, map: Activity) -> anyhow::Result<bool> {
        self.trace
            .publish_models_if_changed(&self.outbox, &self.store, map)
    }

    /// Forces the next map onto a fresh link, whose tunnel has no prior state.
    /// `pub(crate)`: `link.rs`'s redial loop calls this on every fresh dial.
    pub(crate) fn forget_published_models(&self) {
        self.trace.forget_published_models();
    }

    /// Publishes the activity map right away rather than waiting for the next
    /// heartbeat tick, for a change the phone should not sit on for up to a
    /// whole interval: a request landing on a resident's row, or leaving it.
    pub(crate) fn publish_models_now(&self) {
        let counts = self.approvals.pending_approval_counts();
        self.trace
            .publish_models_now(&self.outbox, &self.store, &self.registry, &counts);
    }

    /// Takes the whole activity projection in one registry transaction, then
    /// builds and serializes the direct answer after that transaction has
    /// returned. Paging must not mix rows and generation from two reads, and
    /// queueing while the registry is locked would let a slow link delay every
    /// lifecycle writer.
    pub(crate) fn finished_children_answer(
        &self,
        request: proto::payload::FinishedChildrenRequest,
    ) -> anyhow::Result<proto::payload::FinishedChildrenAnswer> {
        let rows = self
            .registry
            .with(|registry| Ok(registry.finished_children_rows()))?;
        #[cfg(feature = "testing")]
        if let Some(hook) = self
            .finished_children_after_snapshot_hook
            .lock()
            .expect("finished children snapshot hook")
            .take()
        {
            hook();
        }
        Ok(crate::finished_children::answer(&rows, request))
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_finished_children_after_snapshot_hook_for_test(
        &self,
        hook: Arc<dyn Fn() + Send + Sync>,
    ) {
        *self
            .finished_children_after_snapshot_hook
            .lock()
            .expect("finished children snapshot hook") = Some(hook);
    }

    /// How many inbound workers are running: the barrier a test needs after
    /// handing the daemon a message directly — see
    /// `testing::wait_for_inbound_workers`.
    #[cfg(feature = "testing")]
    pub(crate) fn inbound_workers_for_test(&self) -> usize {
        self.inbound_workers.load(Ordering::SeqCst)
    }

    /// Each record's state and whether its shim is connected, for a failing
    /// test's report. `None` when another transaction holds the registry:
    /// reporting must never queue behind the lock a test may be holding.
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

    /// A shim connection that gives up on a write after `write_timeout`, for a
    /// test about a harness that has stopped reading its socket. Every shim a
    /// resident actually registers carries the same kind of bound — see
    /// `SHIM_WRITE_TIMEOUT` in `shims.rs`'s `serve_shim` — only a longer one.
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

    /// The binary for a harness, out of the one config both are declared in.
    ///
    /// Exhaustive, with no catch-all arm: a third harness cannot be added
    /// without this failing to compile, which is the point — a `_` here would
    /// silently start Claude for whatever came next.
    pub(crate) fn harness_bin(&self, harness: Harness) -> &str {
        match harness {
            Harness::ClaudeCode => &self.cfg.claude_bin,
            Harness::Codex => &self.cfg.codex_bin,
        }
    }

    fn launch_spec_for(
        &self,
        model_id: &str,
        dir: &Path,
        harness: Harness,
        options: LaunchOptions,
    ) -> LaunchSpec {
        LaunchSpec {
            model_id: model_id.to_string(),
            unit: crate::launcher::unit_for(model_id),
            dir: dir.to_path_buf(),
            resident_bin: self.cfg.resident_bin.clone(),
            harness_bin: self.harness_bin(harness).to_string(),
            harness,
            adapter_socket: self.cfg.adapter_socket.clone(),
            tunnel_socket: self.cfg.tunnel_socket.clone(),
            registry_path: self.cfg.registry_path.clone(),
            store_dir: self.cfg.store_dir.clone(),
            user: self.user.clone(),
            home: self.home.clone(),
            prompt: options.prompt,
            resume: options.resume,
            allowed_tools: self.cfg.allowed_tools.clone(),
            harness_model: options.harness_model,
            provider: options.provider,
            authority_generation: options.authority_generation,
            authority_policy: options.authority_policy,
            limits: self.cfg.resident_limits(),
            sandbox_bin: self.sandbox_bin.lock().expect("sandbox bin").clone(),
        }
    }

    fn baseline_authority_policy(
        &self,
        dir: &Path,
        harness: Harness,
    ) -> anyhow::Result<crate::grant::AuthorityPolicy> {
        let spec = self.launch_spec_for(
            "authority-policy",
            dir,
            harness,
            LaunchOptions {
                prompt: None,
                resume: None,
                harness_model: None,
                provider: None,
                authority_generation: None,
                authority_policy: None,
            },
        );
        crate::launcher::baseline_authority_policy(&spec)
    }

    /// A relaunch carries only authority that a prior current-generation
    /// registration established. Legacy rows still get the existing baseline
    /// systemd mounts, but no revision is made up for them.
    fn relaunch_authority(
        &self,
        record: &ResidentRecord,
    ) -> anyhow::Result<(Option<String>, Option<crate::grant::AuthorityPolicy>)> {
        if let Some(effective) = record.execution.authority.effective.as_ref() {
            return Ok((
                Some(new_authority_generation()),
                Some(effective.with_resolved_sandbox(crate::grant::ResolvedSandbox::Unknown)?),
            ));
        }
        Ok((
            None,
            Some(self.baseline_authority_policy(&record.dir, record.harness)?),
        ))
    }

    /// Starts a Claude resident: [`start_resident_as`](Self::start_resident_as)
    /// with the default harness filled in. Kept as its own name because the
    /// great majority of callers are tests that have no interest in naming a
    /// harness, and threading one through every one of them would say nothing.
    pub fn start_resident(
        &self,
        dir: &Path,
        mandate_path: &Path,
        prompt: Option<&str>,
    ) -> anyhow::Result<String> {
        self.start_resident_as(dir, mandate_path, prompt, Harness::ClaudeCode)
    }

    /// The same start, for a named harness. A launch from a phone reaches here
    /// with whatever the operator signed.
    pub fn start_resident_as(
        &self,
        dir: &Path,
        mandate_path: &Path,
        prompt: Option<&str>,
        harness: Harness,
    ) -> anyhow::Result<String> {
        self.start_resident_with_identity(
            dir,
            mandate_path,
            prompt,
            harness,
            ResidentIdentity {
                name: None,
                coordinator: false,
                parent_id: None,
                origin: proto::payload::ResidentOrigin::Operator,
                provider: None,
                harness_model: None,
            },
        )
        // The desk's start says what to do about a missing sandbox in the same
        // sentence the phone shows, with the technical cause kept beneath it.
        .map_err(|err| {
            if crate::sandbox_policy::SandboxUnavailable::in_chain(&err) {
                err.context(launch_refusal::SANDBOX)
            } else {
                err
            }
        })
    }

    fn start_resident_with_identity(
        &self,
        dir: &Path,
        mandate_path: &Path,
        prompt: Option<&str>,
        harness: Harness,
        identity: ResidentIdentity<'_>,
    ) -> anyhow::Result<String> {
        let _resource_admission = self.acquire_resident_admission()?;
        // Canonicalize every caller before the occupancy check so symlink
        // aliases cannot name the same working directory as different rows.
        let dir = dir
            .canonicalize()
            .with_context(|| format!("the directory {} could not be resolved", dir.display()))?;
        let dir = dir.as_path();
        let memory_max_bytes = resident_ops::parse_memory_max(&self.cfg.memory_max)
            .context("the configured MemoryMax cannot be bounded")?;
        let (authority_generation, authority_policy) = if self.launcher.attests_authority_policy() {
            (
                Some(new_authority_generation()),
                Some(self.baseline_authority_policy(dir, harness)?),
            )
        } else {
            (None, None)
        };
        // Register before launch so each launch attempt has a stop target.
        // Directory equality is a workspace grouping fact, not an exclusive
        // ownership claim: independent residents have distinct units and
        // traces while the operator remains responsible for shared files.
        //
        // An operator launch is admitted by no resident count and no
        // delegation budget. Those bounds exist so an unattended model cannot
        // fan out without limit; the operator asking for one more resident is
        // not that, and each unit still runs under its own systemd ceilings.
        let model_id = self.registry.with(|registry| {
            let mut make = |model_id: &str| ResidentRecord {
                model_id: model_id.to_string(),
                // Registry and launcher must derive the identical unit identity.
                unit: crate::launcher::unit_for(model_id),
                dir: dir.to_path_buf(),
                mandate_path: mandate_path.to_path_buf(),
                session_id: None,
                state: ResidentState::Starting,
                last_trace_ts: now_ms(),
                disk_bytes: 0,
                reason: None,
                created_at: now_ms(),
                state_since: now_ms(),
                legacy_declared_at: None,
                // A record has no history to owe the trace before it exists.
                marks_owed: Vec::new(),
                // Nor a transcript anything has carried across, nor one owed:
                // a fresh resident has said nothing anywhere yet, and a first
                // launch is not a pick-up of a period a keyboard held.
                imported_through: None,
                import_owed: None,
                // Nor a turn it watched: the resident has not run one yet.
                last_seen_turn_id: None,
                // The model the launch named, if it named one. A launch that
                // named none runs on whatever the harness's own configuration
                // says, which is the operator's decision made somewhere the
                // tunnel cannot see; a name invented here would override it.
                // One that named one is written now, not only after a switch,
                // so a pick-up of a session nobody switched stays on it.
                harness_model: identity.harness_model.map(str::to_string),
                provider: identity.provider,
                name: String::new(),
                parent_id: None,
                origin: proto::payload::ResidentOrigin::Operator,
                capabilities: proto::payload::ResidentCapabilities {
                    coordinator: identity.coordinator,
                    can_spawn: false,
                },
                execution: Default::default(),
                // The harness the operator signed for, written where every
                // later resume, handoff and confinement decision reads it.
                harness,
            };
            // An operator launch that named no one is called after its folder,
            // chosen here, inside the transaction that reserves it, so two
            // nameless launches into one folder cannot both be handed the same
            // free name.
            let operator_unnamed = identity.name.is_none()
                && identity.parent_id.is_none()
                && identity.origin == proto::payload::ResidentOrigin::Operator;
            let default_name = operator_unnamed
                .then(|| registry.default_resident_name(dir))
                .flatten();
            let id = if let Some(name) = identity.name.or(default_name.as_deref()) {
                registry.reserve_named(
                    dir,
                    name,
                    identity.parent_id,
                    identity.origin,
                    proto::payload::ResidentCapabilities {
                        coordinator: identity.coordinator,
                        can_spawn: false,
                    },
                    &mut make,
                )?
            } else {
                if identity.parent_id.is_some()
                    || identity.origin != proto::payload::ResidentOrigin::Operator
                {
                    anyhow::bail!("spawned residents require an explicit name");
                }
                registry.reserve_legacy_named(
                    dir,
                    proto::payload::ResidentCapabilities {
                        coordinator: identity.coordinator,
                        can_spawn: false,
                    },
                    &mut make,
                )?
            };
            registry.set_memory_max_bytes(&id, Some(memory_max_bytes))?;
            if let (Some(generation), Some(policy)) = (&authority_generation, &authority_policy) {
                registry.set_launch_authority(&id, generation, policy.clone())?;
            }
            Ok(id)
        })?;
        if let Err(err) = self.launch_reserved_resident(
            &_resource_admission,
            &model_id,
            dir,
            harness,
            LaunchOptions {
                prompt: prompt.map(str::to_string),
                resume: None,
                harness_model: identity.harness_model.map(str::to_string),
                provider: identity.provider,
                authority_generation,
                authority_policy,
            },
        ) {
            self.free_refused_launch(&model_id);
            return Err(err);
        }
        Ok(model_id)
    }

    /// Removes the row an operator launch reserved, once the launch has
    /// failed and the launcher confirms its unit gone: nothing ran, so the
    /// row holds only a name nobody can use again. Anything short of that
    /// confirmation leaves the row, because it is the stop target for
    /// whatever the launch may have left behind. The removal is `forget`'s
    /// own, with every refusal it has; any answer but `forgotten` leaves the
    /// row as it was. The caller still answers with the launch's own error.
    fn free_refused_launch(&self, model_id: &str) {
        let unit = crate::launcher::unit_for(model_id);
        if self.launcher.liveness(&unit) != Liveness::Gone {
            return;
        }
        match self.forget_resident(model_id) {
            Ok("forgotten") => self.publish_models_now(),
            Ok(answer) => tracing::warn!(
                model_id,
                answer,
                "a launch that never started could not be removed; its row stays"
            ),
            Err(err) => tracing::warn!(
                model_id,
                error = %err,
                "a launch that never started could not be removed; its row stays"
            ),
        }
    }

    /// The shared launcher entry for operator and independently spawned
    /// residents. Callers retain admission through identity/authority writes
    /// and this launch; re-reading a dead predecessor's proof after those
    /// writes would cancel an already admitted operation halfway through.
    fn launch_reserved_resident(
        &self,
        _admission: &crate::resident_slice::ProcessAdmission,
        model_id: &str,
        dir: &Path,
        harness: Harness,
        options: LaunchOptions,
    ) -> anyhow::Result<()> {
        let launched = self
            .launcher
            .launch(&self.launch_spec_for(model_id, dir, harness, options));
        if let Err(err) = launched {
            // Preserve the failed attempt but do not leave it `Starting`
            // forever. What the launcher can see decides between a resident
            // that is provably down and one whose unit could not be read:
            // `Stopped` authorizes resume and irreversible removal, and a
            // launch that reported failure can still have left something
            // behind. Probed before the registry transaction, because the
            // registry's lock excludes every other writer while it is held.
            let liveness = self.launcher.liveness(&crate::launcher::unit_for(model_id));
            let _ = self.registry.with(|registry| {
                registry
                    .apply(
                        model_id,
                        &lifecycle::Event::StartupDeadlinePassed { liveness },
                    )
                    .map(|_| ())
            });
            // A launch that failed on its way out still owes the trace the note
            // that this session never arrived.
            self.drain_owed(model_id);
            return Err(err);
        }
        Ok(())
    }

    /// The directories inside a device-supplied path, with the ones a resident
    /// already owns marked.
    pub(crate) fn list_dir(&self, requested: &str) -> anyhow::Result<Listing> {
        let root = self
            .cfg
            .browse_root
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("no browsable root is configured on this server"))?;
        let path = crate::browse::resolve_within(root, requested)?;
        if !path.is_dir() {
            anyhow::bail!("{} is not a directory", path.display());
        }
        // Use the launch resolver as the single containment authority.
        let names = crate::browse::read_dir_names(root, &path)?;
        let live = self.registry.with(|registry| {
            Ok(registry
                .list()
                .into_iter()
                .filter(|r| !matches!(r.state, ResidentState::Stopped | ResidentState::HandedOff))
                .map(|r| r.dir.clone())
                .collect::<Vec<_>>())
        })?;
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
                // Match canonical registry paths so symlink aliases share the
                // same advisory occupancy count; launch performs the real check.
                let counted = child.canonicalize().unwrap_or_else(|_| child.clone());
                BrowseEntry {
                    sessions: live.iter().filter(|d| **d == counted).count(),
                    modified,
                    name,
                }
            })
            .collect();
        let canonical_root = root.canonicalize()?;
        let parent = if path == canonical_root {
            None
        } else {
            path.parent().map(Path::to_path_buf)
        };
        // Count this directory from the same canonical live set as its children.
        let here_sessions = live.iter().filter(|d| **d == path).count();
        // Refuse non-UTF-8 resolved paths before JSON construction; a UTF-8
        // symlink name may still resolve to a non-UTF-8 target.
        for candidate in std::iter::once(&path)
            .chain(parent.iter())
            .chain(std::iter::once(&canonical_root))
        {
            if candidate.to_str().is_none() {
                anyhow::bail!(
                    "{} is not valid UTF-8 and cannot be listed",
                    candidate.to_string_lossy()
                );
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

    /// Where a file to preview is handed over, when this server previews
    /// anything at all.
    pub(crate) fn preview_socket(&self) -> Option<PathBuf> {
        self.cfg.preview_socket.clone()
    }

    /// Resolves a conversation's file root without treating a native child's
    /// copied `dir` or reported cwd as authority. Native local access is
    /// OwnerUnit-only, capability-gated, and rooted at the verified effective
    /// owner workspace; Remote and Unknown fail closed.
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
        let native_store = self
            .native_store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("native store is unavailable"))?;
        let (admission, native) = native_store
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

        // Re-read the registry after consulting the native store. The policy
        // used below must describe the same native identity as that store
        // snapshot, while no registry transaction nests the store lock.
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

    /// Starts a Claude resident without a prompt, recording the conventional
    /// mandate path. Kept for callers with no harness to name.
    ///
    /// Reached only through `testing::launch_from_wire`, so a build without
    /// that feature has no caller for it. Marked rather than removed: the
    /// tests that use it are the containment suite for device-supplied launch
    /// paths, and they are about the harness-free shape of that call.
    #[cfg_attr(not(feature = "testing"), allow(dead_code))]
    pub(crate) fn launch_from_wire(&self, requested: &str, create: bool) -> anyhow::Result<String> {
        self.launch_from_wire_as(requested, create, Harness::ClaudeCode)
    }

    /// The same, for the harness the device signed for.
    pub(crate) fn launch_from_wire_as(
        &self,
        requested: &str,
        create: bool,
        harness: Harness,
    ) -> anyhow::Result<String> {
        self.launch_from_wire_named_as(
            requested,
            create,
            harness,
            None,
            false,
            LaunchModel::default(),
        )
        .map(|launched| launched.model_id)
    }

    pub(crate) fn launch_from_wire_named_as(
        &self,
        requested: &str,
        create: bool,
        harness: Harness,
        name: Option<&str>,
        coordinator: bool,
        model: LaunchModel<'_>,
    ) -> anyhow::Result<Launched> {
        self.ensure_resident_launch_allowed()?;
        let (row, harness_model) = launch_provider(harness, model)?;
        // Held to the last offer this row answered, which is in memory: the
        // check asks nothing of a harness or of Ollama, so a launch never
        // waits on either. A row never asked, or one whose offer was
        // incomplete, is not checked.
        if let Some(harness_model) = harness_model {
            if self
                .launch_models()
                .check_offered(row, harness_model)
                .is_err()
            {
                return Err(anyhow::anyhow!(
                    "{harness_model:?} is not in the {} row's last offer",
                    row.key()
                )
                .context(proto::payload::LaunchRefusal::ModelNotOffered.as_wire()));
            }
        }
        // A blank name is no name: the app sends what was typed, trimmed, so
        // an empty field arrives as `Some("")` and means "call it after the
        // folder", not a name to be refused.
        let name = name.filter(|n| !n.trim().is_empty());
        // Launch must name its write grant; empty must not default to the root.
        if requested.is_empty() {
            return Err(anyhow::anyhow!("a launch must name a directory")
                .context(launch_refusal::NO_FOLDER));
        }
        if coordinator {
            let codex_version_supported = match harness {
                Harness::ClaudeCode => crate::mcp::claude_mcp_supported(self.harness_bin(harness)),
                Harness::Codex => crate::mcp::codex_mcp_supported(self.harness_bin(harness)),
            };
            if !crate::mcp::resident_mcp_enabled(
                harness,
                codex_version_supported,
                crate::mcp::synthetic_mcp_relay_enabled(),
            ) {
                return Err(anyhow::anyhow!(
                    "coordinator launch requires a harness whose --version answers in time with a first line naming it (codex-cli <version> or <version> (Claude Code))"
                )
                .context(launch_refusal::NOT_A_COORDINATOR));
            }
        }
        let root = self.cfg.browse_root.as_deref().ok_or_else(|| {
            anyhow::anyhow!("no browsable root is configured on this server")
                .context(launch_refusal::NOT_SET_UP)
        })?;
        let path = crate::browse::resolve_within(root, requested).map_err(|err| {
            let clause = if err.downcast_ref::<crate::browse::OutsideRoot>().is_some() {
                launch_refusal::OUTSIDE
            } else {
                launch_refusal::UNUSABLE
            };
            err.context(clause)
        })?;
        if !path.exists() {
            if !create {
                return Err(anyhow::anyhow!("{} does not exist", path.display())
                    .context(launch_refusal::MISSING));
            }
            std::fs::create_dir_all(&path)
                .with_context(|| format!("creating {}", path.display()))
                .context(launch_refusal::NOT_CREATED)?;
        } else if !path.is_dir() {
            return Err(anyhow::anyhow!("{} is not a directory", path.display())
                .context(launch_refusal::NOT_A_FOLDER));
        }
        // Recheck containment after creation because the previously absent leaf
        // may have become a symlink. This narrows, but does not close, the path
        // race before the sandbox resolves its writable paths.
        let path = path.canonicalize().context(launch_refusal::UNUSABLE)?;
        // Name the requested path to the device; log escaped targets server-side.
        if let Err(err) = crate::browse::within_root(root, &path) {
            tracing::warn!(
                requested,
                resolved = %path.display(),
                error = %err,
                "a launch resolved outside the browsable root after the directory was prepared"
            );
            return Err(anyhow::anyhow!("{requested} is outside the browsable root")
                .context(launch_refusal::OUTSIDE));
        }
        let mandate = path.join("agents/mandate.md");
        self.start_resident_with_identity(
            &path,
            &mandate,
            None,
            harness,
            ResidentIdentity {
                name,
                coordinator,
                parent_id: None,
                origin: proto::payload::ResidentOrigin::Operator,
                provider: row.provider,
                harness_model,
            },
        )
        .map(|model_id| Launched {
            model_id,
            row,
            harness_model: harness_model.map(str::to_string),
        })
        .map_err(|err| {
            let clause = if err
                .downcast_ref::<crate::sandbox_policy::SandboxUnavailable>()
                .is_some()
            {
                launch_refusal::SANDBOX
            } else if err.downcast_ref::<crate::registry::NameTaken>().is_some() {
                launch_refusal::NAME_TAKEN
            } else if matches!(
                err.downcast_ref::<crate::registry::NameError>(),
                Some(crate::registry::NameError::TooLong { .. })
            ) {
                launch_refusal::NAME_TOO_LONG
            } else {
                launch_refusal::FAILED
            };
            err.context(clause)
        })
    }

    /// Reads recorded state without inferring process liveness.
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

    /// One reconciliation pass, now, for a caller that wants it rather than the
    /// loop's next tick. A control plane's own restart ends every resident it
    /// started, so the records it inherits describe processes nothing in this
    /// process has ever seen.
    pub fn reconcile(&self) {
        self.reconcile_records();
    }

    /// Stops `unit` through the launcher and, once the launcher has
    /// positively confirmed it gone, removes the directories its launches
    /// were given (their private tmp and policy). Every resident stop goes
    /// through here, so a confirmed stop is the moment those go; an
    /// unconfirmed one leaves them for the process that may still use them.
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

    /// Per-model lifecycle gate; the outer map is never held during an operation.
    fn stop_gate(&self, model_id: &str) -> Arc<Mutex<()>> {
        self.stop_gates
            .lock()
            .expect("stop gates")
            .entry(model_id.to_string())
            .or_default()
            .clone()
    }

    /// Cross-process lifecycle serialization shared by the daemon and every
    /// `Cp::open` one-shot handle. When these guards are nested, their order is
    /// local resident gate → this lifecycle flock → coordinator admission →
    /// native projection → message projection → a short Registry transaction
    /// (whose own local and OS file locks are internal to `RegistryGate`). A
    /// read used only to locate an owner is completed before these claims are
    /// acquired. Registry transactions never span launcher or socket I/O, and
    /// trace drains/publishing happen after the lifecycle claims are released.
    ///
    /// The stable owner-only flock file lives under the private
    /// `store_dir/control` area (not beside trace channels, since tracing may
    /// fail precisely when the daemon must still stop an owner). It is never
    /// renamed or unlinked; the kernel releases it if a command dies
    /// mid-operation. The resident id is hashed so its filename is unambiguous
    /// without exposing a workspace/session id.
    fn resident_lifecycle_lock(&self, model_id: &str) -> anyhow::Result<FileLock> {
        let digest = Sha256::digest(model_id.as_bytes());
        let control = crate::native::control_dir(&self.cfg.store_dir)?;
        let path = control.join(format!("lifecycle-{}.lock", hex::encode(digest)));
        #[cfg(feature = "testing")]
        if let Some(hook) = self
            .lifecycle_flock_contention_hook
            .lock()
            .expect("lifecycle flock contention hook")
            .clone()
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            use std::os::unix::io::AsRawFd as _;
            let file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .mode(0o600)
                .open(&path)?;
            // This probe is intentionally on the exact stable file the
            // production blocking acquisition takes immediately below. It is
            // observable only when the kernel says another process/thread
            // actually owns that flock; an intent-to-call signal cannot stand
            // in for this contention evidence.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
            } else {
                let error = std::io::Error::last_os_error();
                if matches!(error.raw_os_error(), Some(libc::EWOULDBLOCK)) {
                    hook(model_id);
                } else {
                    return Err(error.into());
                }
            }
        }
        lockfile::exclusive(&path, true)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_lifecycle_flock_contention_hook_for_test(
        &self,
        hook: Arc<dyn Fn(&str) + Send + Sync>,
    ) {
        *self
            .lifecycle_flock_contention_hook
            .lock()
            .expect("lifecycle flock contention hook") = Some(hook);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_hard_stop_after_launcher_confirmed_hook_for_test(
        &self,
        hook: Arc<dyn Fn(&str) + Send + Sync>,
    ) {
        *self
            .hard_stop_after_launcher_confirmed_hook
            .lock()
            .expect("hard stop launcher hook") = Some(hook);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_hard_stop_after_intent_persisted_hook_for_test(
        &self,
        hook: Arc<dyn Fn(&str) + Send + Sync>,
    ) {
        *self
            .hard_stop_after_intent_persisted_hook
            .lock()
            .expect("hard stop intent hook") = Some(hook);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_owner_intent_recovery_hook_for_test(
        &self,
        hook: Arc<dyn Fn(&str) + Send + Sync>,
    ) {
        *self
            .owner_intent_recovery_hook
            .lock()
            .expect("owner intent recovery hook") = Some(hook);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_lost_resident_after_probe_hook_for_test(
        &self,
        hook: Arc<dyn Fn(&str) + Send + Sync>,
    ) {
        *self
            .lost_resident_after_probe_hook
            .lock()
            .expect("lost resident probe hook") = Some(hook);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set_lost_resident_complete_hook_for_test(
        &self,
        hook: Arc<dyn Fn(&str) + Send + Sync>,
    ) {
        *self
            .lost_resident_complete_hook
            .lock()
            .expect("lost resident completion hook") = Some(hook);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn fail_cancel_settlement_after_append_for_test(&self) {
        self.cancel_settlement_fail_after_append
            .store(true, Ordering::SeqCst);
    }

    #[cfg(feature = "testing")]
    fn hard_stop_after_launcher_confirmed_for_test(&self, model_id: &str) {
        let hook = self
            .hard_stop_after_launcher_confirmed_hook
            .lock()
            .expect("hard stop launcher hook")
            .clone();
        if let Some(hook) = hook {
            hook(model_id);
        }
    }

    #[cfg(feature = "testing")]
    fn hard_stop_after_intent_persisted_for_test(&self, model_id: &str) {
        let hook = self
            .hard_stop_after_intent_persisted_hook
            .lock()
            .expect("hard stop intent hook")
            .clone();
        if let Some(hook) = hook {
            hook(model_id);
        }
    }

    #[cfg(feature = "testing")]
    fn owner_intent_recovery_for_test(&self) {
        let hook = self
            .owner_intent_recovery_hook
            .lock()
            .expect("owner intent recovery hook")
            .clone();
        if let Some(hook) = hook {
            hook("");
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn lost_resident_after_probe_for_test(&self, model_id: &str) {
        let hook = self
            .lost_resident_after_probe_hook
            .lock()
            .expect("lost resident probe hook")
            .clone();
        if let Some(hook) = hook {
            hook(model_id);
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn lost_resident_complete_for_test(&self, model_id: &str) {
        let hook = self
            .lost_resident_complete_hook
            .lock()
            .expect("lost resident completion hook")
            .clone();
        if let Some(hook) = hook {
            hook(model_id);
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn with_stop_gate_for_test<T>(&self, model_id: &str, body: impl FnOnce() -> T) -> T {
        let gate = self.stop_gate(model_id);
        let _guard = gate.lock().expect("resident stop gate");
        body()
    }

    /// Stops through the launcher's freeze/kill/confirm path. Success requires
    /// confirmed death; `interrupted` additionally requires a successful relaunch.
    pub fn stop_resident(&self, model_id: &str, mode: StopMode) -> anyhow::Result<&'static str> {
        let _resource_admission = (mode == StopMode::Interrupt)
            .then(|| self.acquire_resident_admission())
            .transpose()?;
        // Serialize each model's read-kill-write sequence without making a
        // wedged resident block lifecycle work for other models.
        #[cfg(feature = "testing")]
        if mode == StopMode::Stop {
            self.grant_gate_hook_for_test("hard-stop-before-gate");
        }
        let gate = self.stop_gate(model_id);
        let stopped = {
            let _stopping = gate.lock().expect("stop gate");
            let native_target = self.registry.with(|registry| {
                Ok(registry.get(model_id).is_some_and(|record| {
                    record.execution.kind == proto::payload::ExecutionKind::Native
                }))
            })?;
            let _in_flight = (!native_target).then(|| KillInFlight::new(&self.trace, model_id));
            if !native_target && self.shims.is_bound() {
                // Publish the transient marker before the cross-process claim:
                // publication is not part of the lifecycle decision and must
                // not be kept inside the claim's critical section.
                self.publish_models_now();
            }
            let _lifecycle = self.resident_lifecycle_lock(model_id)?;
            #[cfg(feature = "testing")]
            if mode == StopMode::Stop {
                self.grant_gate_hook_for_test("hard-stop-gate-acquired");
            }
            let stopped = self.stop_resident_locked(model_id, mode, None);
            if mode == StopMode::Stop && matches!(stopped, Ok("stopped" | "not-found")) {
                self.settle_write_grants_after_stop(model_id);
            }
            stopped
        };
        #[cfg(feature = "testing")]
        if mode == StopMode::Stop {
            self.grant_gate_hook_for_test("hard-stop-gate-released");
        }
        if let Err(error) = self.reconcile_native_cancel_settlements() {
            tracing::warn!(model_id, error = %error, "native cancellation settlement remains owed");
        }
        // Outside the gate the kill was ordered under, because the drain takes
        // the same one. A stop from the phone is handled in this process, so its
        // mark is owed here and can be written now rather than waiting up to a
        // reconciliation interval to appear on the screen the operator is
        // watching while they stop it.
        self.drain_owed(model_id);
        stopped
    }

    /// Kill path with the model gate already held. `declare` is the intent a
    /// caller writes *before* the kill, so a shim close landing in another
    /// process at the moment the resident dies knows what the death meant. The
    /// registry file carries that, not a mutex: `handoff` and `stop --interrupt`
    /// run in a one-shot CLI process, and no mutex spans two processes.
    fn stop_resident_locked(
        &self,
        model_id: &str,
        mode: StopMode,
        declare: Option<lifecycle::Event>,
    ) -> anyhow::Result<&'static str> {
        if self.registry.with(|registry| {
            Ok(registry.get(model_id).is_some_and(|record| {
                record.execution.kind == proto::payload::ExecutionKind::Native
            }))
        })? {
            anyhow::bail!(
                "native resident {model_id} has no independent unit; stop its authenticated owner explicitly"
            );
        }
        // An interrupt is a restart, not a hard stop. Refuse it before the
        // in-flight marker, restart declaration, or launcher stop can turn a
        // no-op lifecycle event into a real kill/relaunch.
        if mode == StopMode::Interrupt
            && self.registry.with(|registry| {
                Ok(registry
                    .get(model_id)
                    .is_some_and(|record| record.state == ResidentState::Reconfiguring))
            })?
        {
            return Ok("reconfiguring");
        }
        // The transient in-flight marker and map publication are owned by
        // `stop_resident` before it takes the shared lifecycle claim. The
        // one-shot `handoff` path has no live adapter to publish through.
        let Some(rec) = self
            .registry
            .with(|registry| Ok(registry.get(model_id).cloned()))?
        else {
            let retirement_started = self
                .retirement_store
                .as_ref()
                .map(|retirements| {
                    retirements
                        .lock()
                        .expect("retirement store")
                        .get(model_id)
                        .map(|record| record.is_some())
                })
                .transpose()?
                .unwrap_or(false);
            if retirement_started {
                self.complete_retirement_after_missing_stop_record_with_stop_claims_held(model_id)?;
                return Ok("forgotten");
            }
            return Ok("not-found");
        };
        let declare = match (mode, declare) {
            (_, Some(ev)) => Some(ev),
            // Without a reported session a relaunch would create new,
            // contextless work, so there is no restart to declare.
            (StopMode::Interrupt, None) if rec.session_id.is_some() => {
                Some(lifecycle::Event::RestartDeclared)
            }
            _ => None,
        };
        if let Some(ev) = &declare {
            self.registry.with(|registry| {
                if registry.apply(model_id, ev)?.is_some() {
                    // The write stamped the record itself.
                    return Ok(());
                }
                // A declaration the machine had nothing to write still opens
                // the window reconciliation measures, and the kill and any
                // relaunch that follow spend it. Without this, an interrupt of
                // a record already `starting` would enter its relaunch
                // carrying a stamp already past the deadline, and the next
                // pass would read a resident that is coming up as one that
                // never arrived.
                registry.touch_state(model_id, now_ms())
            })?;
        }
        let hard_stop_intent = if mode == StopMode::Stop && declare.is_none() {
            Some(self.registry.with(|registry| {
                let current = registry.get(model_id).ok_or_else(|| {
                    anyhow::anyhow!("resident {model_id} disappeared before Stop")
                })?;
                registry.prepare_owner_hard_stop_intent(
                    model_id,
                    current.state,
                    current.state_since,
                )
            })?)
        } else {
            None
        };
        #[cfg(feature = "testing")]
        if hard_stop_intent.is_some() {
            self.hard_stop_after_intent_persisted_for_test(model_id);
        }
        let stopped = self.stop_unit(&rec.unit);
        #[cfg(feature = "testing")]
        if mode == StopMode::Stop
            && declare.is_none()
            && matches!(&stopped, Ok(StopOutcome::Stopped | StopOutcome::NotFound))
        {
            self.hard_stop_after_launcher_confirmed_for_test(model_id);
        }
        // Both confirmed outcomes end the harness that asked. An interrupt's
        // relaunch is a new one, which knows nothing of the old request ids.
        if let Ok(StopOutcome::Stopped | StopOutcome::NotFound) = &stopped {
            self.drop_pending_approvals(model_id);
            // The unit is positively gone, so whatever the last sweep saw
            // holding it up is over. Left for the sweep to notice, the row
            // would carry an account of a stop under a `Stopped` label for up
            // to a whole reconciliation interval.
            self.trace.clear_settling(model_id);
        }
        let stopped = match stopped {
            Ok(stopped) => stopped,
            Err(error) => {
                if let Some(intent) = hard_stop_intent
                    .as_ref()
                    .filter(|_| rec.reason.as_deref() != Some(lifecycle::REASON_DISK_EMERGENCY))
                {
                    if let Err(clear_error) = self.registry.with(|registry| {
                        registry
                            .clear_owner_hard_stop_intent(model_id, intent)
                            .map(|_| ())
                    }) {
                        tracing::warn!(
                            model_id,
                            error = %clear_error,
                            "an unconfirmed hard Stop intent could not be cleared"
                        );
                    }
                }
                return Err(error);
            }
        };
        let confirmed_event = if rec.reason.as_deref() == Some(lifecycle::REASON_DISK_EMERGENCY) {
            lifecycle::Event::DiskEmergencyStopConfirmed
        } else {
            lifecycle::Event::KillConfirmed
        };
        match stopped {
            StopOutcome::NotFound => {
                self.apply_confirmed_owner_outcome(
                    model_id,
                    &confirmed_event,
                    Self::confirmed_stop_native_outcome(mode, declare.as_ref()),
                )?;
                Ok("not-found")
            }
            StopOutcome::Failed(why) => {
                // Unconfirmed death cannot justify a down state. Only a
                // declaration has something to take back; the machine takes it
                // back only from the state the declaration wrote, so an
                // outcome that landed while the kill was trying wins.
                if declare.is_some() {
                    if let Err(err) = self.registry.with(|registry| {
                        registry
                            .apply(model_id, &lifecycle::Event::KillFailed)
                            .map(|_| ())
                    }) {
                        tracing::warn!(
                            model_id,
                            error = %err,
                            "a stop was not confirmed and the record could not be put back to what it was"
                        );
                    }
                }
                if let Some(intent) = hard_stop_intent
                    .as_ref()
                    .filter(|_| rec.reason.as_deref() != Some(lifecycle::REASON_DISK_EMERGENCY))
                {
                    if let Err(err) = self.registry.with(|registry| {
                        registry
                            .clear_owner_hard_stop_intent(model_id, intent)
                            .map(|_| ())
                    }) {
                        tracing::warn!(model_id, error = %err, "an unconfirmed hard Stop intent could not be cleared");
                    }
                }
                tracing::warn!(model_id, unit = %rec.unit, reason = %why, "the stop was not confirmed");
                Ok("failed")
            }
            StopOutcome::Stopped => {
                let relaunch = match mode {
                    StopMode::Stop => None,
                    StopMode::Interrupt => {
                        if rec.session_id.is_none() {
                            tracing::info!(
                                model_id,
                                unit = %rec.unit,
                                "the resident was stopped and not brought back: it had reported no session to resume"
                            );
                        }
                        rec.session_id.clone()
                    }
                };
                let Some(session_id) = relaunch else {
                    self.apply_confirmed_owner_outcome(
                        model_id,
                        &confirmed_event,
                        Self::confirmed_stop_native_outcome(mode, declare.as_ref()),
                    )?;
                    return Ok("stopped");
                };
                // No confirmed kill is raised on the way to a relaunch, and
                // that omission is load bearing rather than an oversight. The
                // record already declared its restart; settling it down in
                // between would put a state on disk that authorizes an
                // irreversible `forget` — asked for from the phone, in the
                // daemon process, which this model's gate does not reach from
                // the one-shot CLI running the interrupt — for a session that
                // is coming straight back. The trace would be gone.
                //
                // A record the declaration could not move is raised by the
                // launch instead; one it could is already where the launch
                // would put it, and the machine writes nothing. Either way the
                // declaration above opened the window this relaunch spends, so
                // nothing here needs to restart it.
                self.apply_confirmed_owner_outcome(
                    model_id,
                    &lifecycle::Event::Launched,
                    Self::confirmed_stop_native_outcome(mode, declare.as_ref()),
                )?;
                *self.last_resume.lock().expect("last_resume") = Some(session_id.clone());
                // Transcript resume restores context except the interrupted turn.
                let (authority_generation, authority_policy) =
                    if self.launcher.attests_authority_policy() {
                        self.relaunch_authority(&rec)?
                    } else {
                        self.registry
                            .with(|registry| registry.clear_launch_authority(model_id))?;
                        (None, None)
                    };
                if let (Some(generation), Some(policy)) = (&authority_generation, &authority_policy)
                {
                    self.registry.with(|registry| {
                        registry.set_launch_authority(model_id, generation, policy.clone())
                    })?;
                }
                let relaunched = self.launcher.launch(&self.launch_spec_for(
                    model_id,
                    &rec.dir,
                    rec.harness,
                    LaunchOptions {
                        prompt: None,
                        resume: Some(session_id),
                        harness_model: rec.harness_model.clone(),
                        provider: rec.provider,
                        authority_generation,
                        authority_policy,
                    },
                ));
                if let Err(err) = relaunched {
                    // Confirmed kill plus failed relaunch is honestly `stopped`.
                    // The sandbox line goes in the warning: this path is
                    // reached from the command line only, so the log is
                    // where its reader looks.
                    let sandbox = crate::sandbox_policy::SandboxUnavailable::in_chain(&err)
                        .then_some(launch_refusal::SANDBOX);
                    tracing::warn!(
                        model_id,
                        error = %err,
                        sandbox,
                        "the resident was stopped but could not be brought back"
                    );
                    // `Gone` is not a guess here: the launcher confirmed this
                    // unit dead moments ago and nothing was started in its
                    // place, which is stronger evidence than a fresh probe.
                    if let Err(err) = self.registry.with(|registry| {
                        registry
                            .apply(
                                model_id,
                                &lifecycle::Event::StartupDeadlinePassed {
                                    liveness: Liveness::Gone,
                                },
                            )
                            .map(|_| ())
                    }) {
                        tracing::warn!(
                            model_id,
                            error = %err,
                            "the resident is down but the registry still records it as starting"
                        );
                    }
                    return Ok("stopped");
                }
                Ok("interrupted")
            }
        }
    }

    /// Relaunches a stopped session, refusing states that could create a second
    /// transcript writer or records with no session to resume.
    pub(crate) fn resume_resident(
        &self,
        model_id: &str,
        prompt: Option<String>,
    ) -> anyhow::Result<&'static str> {
        // Serialize resume's read-launch-write sequence with other lifecycle work.
        let gate = self.stop_gate(model_id);
        let resumed = {
            let _resuming = gate.lock().expect("resume gate");
            let _lifecycle = self.resident_lifecycle_lock(model_id)?;
            self.resume_resident_locked(model_id, prompt)
        };
        // Outside the gate, which the drain takes for itself. A pick-up asked
        // for from the phone is decided in this process, so what it owes — the
        // held period and the mark — can be written the moment it is owed; the
        // operator's own `tunel-cp resume` runs somewhere else and leaves both
        // for this daemon to find.
        //
        // After the launch here, and before the relaunched harness's first
        // record either way. The launch only starts a unit; its shim's first
        // message is drained in `serve_shim` *before* that message is handled,
        // so whichever of the two drains gets there first, the keyboard's
        // conversation is in the channel ahead of anything the new harness says.
        self.drain_owed(model_id);
        resumed
    }

    /// The body of [`resume_resident`](Self::resume_resident), with the model's
    /// gate already held.
    fn resume_resident_locked(
        &self,
        model_id: &str,
        prompt: Option<String>,
    ) -> anyhow::Result<&'static str> {
        let _resource_admission = match self.acquire_resident_admission() {
            Ok(guard) => guard,
            Err(error) => return Ok(crate::resident_slice::admission_refusal_word(&error)),
        };
        let Some(rec) = self.registry.with(|r| Ok(r.get(model_id).cloned()))? else {
            return Ok("not-found");
        };
        if rec.execution.kind == proto::payload::ExecutionKind::Native {
            return Ok("native");
        }
        // Durable state says whether evidence is needed; it never stands in for
        // the evidence, so this cannot return before the check it was handed.
        match lifecycle::verdict(rec.state, lifecycle::Action::PickUp) {
            lifecycle::Verdict::Refused(word) => return Ok(word),
            lifecycle::Verdict::Allowed | lifecycle::Verdict::NeedsFreeSession => {}
        }
        let Some(session_id) = rec.session_id.clone() else {
            return Ok("no-session");
        };
        // Best-effort process scan catches common second-writer conflicts but
        // cannot prove that no process holds the session.
        //
        // **Known weakening for Codex, kept deliberately.** This asks for the
        // narrow rule — a process that names the session id — which for Codex
        // sees only the case where a thread id was typed out: `codex resume`
        // reached through its picker or with `--last` puts no id in argv at
        // all. The wider rule that `forget` uses would read any untargeted
        // `codex resume` in this directory as a holder, and it can be wrong
        // about that; a pick-up refused with no cause the operator can see is
        // friction on the common path, where a refused deletion costs a retry.
        // So the weakening stays here and is not protection: a convenience
        // check that catches a common mistake.
        if session_in_use(
            &session_id,
            Path::new(self.harness_bin(rec.harness)),
            HolderRule::IdNamed,
        ) {
            return Ok("in-use");
        }
        // Everything said at a keyboard while this session was down is owed to
        // the trace from here, and **this process may not be the one to write
        // it**: `resume_resident` is the phone's path onto a pick-up and the
        // operator's own `tunel-cp resume` — the line `handoff` prints — is the
        // same function in a one-shot process, whose per-process sequence cache
        // would collide with the daemon's own and whose outbox has no dial loop
        // to deliver anything through. So the debt is recorded and the daemon
        // discharges it, exactly as a lifecycle mark is.
        //
        // Recorded *before* `Launched`, in the same registry transaction, and
        // that ordering is the whole of it. `owe_import` captures the bound from
        // the state this record is about to leave, and `Launched` restamps
        // `state_since` — so a pick-up that merely skipped the import would move
        // the bound past the keyboard's conversation and make it unimportable
        // forever, which is a silent loss where this round has consistently
        // bought a visible duplicate instead. A process that dies between the
        // two saves leaves an obligation the daemon still honours; one that dies
        // after both leaves the same. The one thing that cannot happen is a
        // moved bound with nothing owed.
        //
        // The write below is also what gives the relaunch its window to connect:
        // it stamps the record, and reconciliation ages from that stamp.
        //
        // **Every record owes it, and the two harnesses discharge it by
        // different routes.** For Claude the daemon reads the transcript file
        // the harness leaves behind. For Codex there is no file this may read:
        // the thread's history is answered over the harness's own protocol,
        // which only a shim speaks and only while a resident is running — so
        // the relaunched shim forwards the period and `on_held_done` discharges
        // the debt. What the debt buys is the same in both cases and is the
        // reason it is recorded for a route that usually delivers on its own:
        // without it the account exists only if the shim's resume succeeds and
        // every one of its messages arrives, and a shim killed after the reply,
        // or a spool that overflowed and dropped its newest records, would each
        // leave the remainder unaccounted with nothing owed and no retry.
        self.registry.with(|r| {
            r.owe_import(model_id)?;
            r.apply(model_id, &lifecycle::Event::Launched).map(|_| ())
        })?;
        *self.last_resume.lock().expect("last_resume") = Some(session_id.clone());
        let (authority_generation, authority_policy) = if self.launcher.attests_authority_policy() {
            self.relaunch_authority(&rec)?
        } else {
            self.registry
                .with(|registry| registry.clear_launch_authority(model_id))?;
            (None, None)
        };
        if let (Some(generation), Some(policy)) = (&authority_generation, &authority_policy) {
            self.registry.with(|registry| {
                registry.set_launch_authority(model_id, generation, policy.clone())
            })?;
        }
        let launched = self.launcher.launch(&self.launch_spec_for(
            model_id,
            &rec.dir,
            rec.harness,
            LaunchOptions {
                prompt,
                resume: Some(session_id),
                harness_model: rec.harness_model.clone(),
                provider: rec.provider,
                authority_generation,
                authority_policy,
            },
        ));
        if let Err(err) = launched {
            tracing::warn!(model_id, error = %err, "the resident could not be brought back");
            // Told apart so the phone can say what to do about it: the fix is
            // at the desk, and another pick-up would meet the same sandbox.
            let word = if crate::sandbox_policy::SandboxUnavailable::in_chain(&err) {
                "sandbox-unavailable"
            } else {
                "failed"
            };
            // Probed before the transaction: the registry's lock excludes every
            // other writer, in this process and in any one-shot CLI, for as
            // long as it is held.
            let liveness = self.launcher.liveness(&rec.unit);
            let confirmed_gone = liveness == Liveness::Gone;
            let event = lifecycle::Event::StartupDeadlinePassed { liveness };
            let result = if confirmed_gone {
                // Nothing came up, so the session is where it was before the
                // pick-up: its state, label and history stay, and the trace
                // says why it did not come back. "Never started" would be
                // true of this attempt and false of the session.
                let because = if word == "sandbox-unavailable" {
                    launch_refusal::SANDBOX
                } else {
                    launch_refusal::FAILED
                };
                self.restore_refused_pick_up(model_id, &rec, because)
            } else {
                self.registry
                    .with(|r| r.apply(model_id, &event).map(|_| ()))
            };
            if let Err(err) = result {
                tracing::warn!(
                    model_id,
                    error = %err,
                    "the resident is down but the registry still records it as starting"
                );
            }
            return Ok(word);
        }
        // No trace write anywhere on this path — not the mark, and not the
        // keyboard's words. This can run in a one-shot CLI process
        // (`tunel-cp resume`) as easily as in this daemon, and only the
        // daemon can both order a channel's sequence correctly (see
        // `TraceStore`'s per-process cache) and actually deliver a live
        // frame (a one-shot process runs no dial loop to deliver one
        // through). The transaction above recorded both debts under the
        // registry lock the two processes share; the daemon writes them,
        // either on this call's own drain or on its next pass.
        Ok("resumed")
    }

    /// The order in which a bulk removal visits `model_ids`: indices into the
    /// slice, deepest ancestry first, ties kept in request order. Read from one
    /// registry snapshot. Any descendant is strictly deeper than its ancestor,
    /// so every child named in the request is visited before its parent.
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

    /// Stops with confirmed death before returning a terminal resume command;
    /// otherwise a second writer could open the same transcript.
    pub fn handoff(&self, model_id: &str) -> anyhow::Result<String> {
        // The handover is declared before the kill, not recorded after it. The
        // registry communicates that across processes; this gate covers only
        // local races.
        let gate = self.stop_gate(model_id);
        let _handing_off = gate.lock().expect("handoff gate");
        let _lifecycle = self.resident_lifecycle_lock(model_id)?;
        let (session_id, harness, provider, harness_model, state, execution_kind) = self
            .registry
            .with(|registry| {
                Ok(registry.get(model_id).map(|r| {
                    (
                        r.session_id.clone(),
                        r.harness,
                        r.provider,
                        r.harness_model.clone(),
                        r.state,
                        r.execution.kind,
                    )
                }))
            })?
            .ok_or_else(|| {
                anyhow::anyhow!("resident {model_id} has no session id yet; nothing to hand over")
            })?;
        if execution_kind == proto::payload::ExecutionKind::Native {
            anyhow::bail!(
                "native resident {model_id} cannot be handed off as an independent process"
            );
        }
        if state == ResidentState::Reconfiguring {
            anyhow::bail!("resident {model_id} is reconfiguring; refusing handoff");
        }
        let session_id = session_id.ok_or_else(|| {
            anyhow::anyhow!("resident {model_id} has no session id yet; nothing to hand over")
        })?;
        let open_it = resume_command(harness, provider, harness_model.as_deref(), &session_id);
        match self.stop_resident_locked(
            model_id,
            StopMode::Stop,
            Some(lifecycle::Event::HandoffDeclared),
        )? {
            // No trace write here. `handoff` always runs in a one-shot CLI
            // process — its own `TraceStore` opens a fresh, process-local
            // sequence cache that a long-running daemon appending to the
            // same channel later has no way to learn about, and it holds no
            // dial loop to deliver a marker live even if the sequence were
            // safe. Both were true of this record even though neither was
            // true of every other trace write this codebase had ever made,
            // which is exactly what made it easy to get wrong here. What the
            // confirmed kill inside `stop_resident_locked` did instead is
            // record, under the registry lock, that this handover owes the
            // trace a mark; the daemon writes it, and would still write it if
            // this process died on the next line.
            "stopped" | "not-found" => Ok(open_it),
            result => {
                anyhow::bail!(
                    "resident {model_id} could not be confirmed stopped (stop result: \
                     {result}); refusing to hand over a session that may still have a live \
                     writer — retry the handoff, or check the resident directly, before \
                     opening `{open_it}`"
                )
            }
        }
    }

    /// The operator's own pick-up. A thin wrapper over `resume_resident`, so
    /// the CLI and the phone route through the exact same decision rather
    /// than each holding its own copy of the rule.
    pub fn resume(&self, model_id: &str) -> anyhow::Result<()> {
        match self.resume_resident(model_id, None)? {
            "resumed" => Ok(()),
            "resource-safety-unavailable" => {
                anyhow::bail!(crate::resident_slice::UNAVAILABLE_REASON)
            }
            "disk-emergency" => anyhow::bail!(crate::resident_slice::DISK_EMERGENCY_REASON),
            "disk-safety-unavailable" => {
                anyhow::bail!(crate::resident_slice::DISK_UNAVAILABLE_REASON)
            }
            "sandbox-unavailable" => anyhow::bail!(launch_refusal::SANDBOX),
            "not-found" => anyhow::bail!("no resident {model_id}"),
            "no-session" => anyhow::bail!("resident {model_id} has no session to resume"),
            "in-use" => anyhow::bail!(
                "resident {model_id}'s session still has a live harness — close that terminal \
                 first; two processes on one session corrupt the transcript"
            ),
            // The operator's words outermost, the reason beneath them for
            // whoever reads the whole chain.
            "unreachable" => Err(anyhow::anyhow!(
                "resident {model_id} could not be confirmed stopped, so resuming it now could \
                 start a second writer onto its transcript"
            )
            .context(PICK_UP_STOP_FIRST)),
            other => anyhow::bail!("resident {model_id} was not resumed: {other}"),
        }
    }

    /// Follows appended trace bytes by offset, avoiding a full-store rescan on
    /// every poll while remaining safe against a live writer.
    pub fn tail(&self, model_id: &str) -> anyhow::Result<()> {
        let channel = format!("trace/{model_id}");
        let path = self.store.channel_path(&channel);
        let mut offset: u64 = 0;
        // Retain a partial final record until its newline arrives.
        let mut pending = String::new();
        loop {
            match std::fs::File::open(&path) {
                Ok(mut f) => {
                    // The store evicts by rewriting a channel's file with its
                    // oldest records dropped, so this file can be shorter than
                    // it was on the last pass. Seeking to a remembered offset
                    // past the end of it reads nothing, for ever — the follow
                    // would go silent from the first eviction onward and never
                    // recover. Start again from the top instead: the records
                    // in between were already printed, and the ones repeated
                    // after a shrink are bounded by what the channel now holds.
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
                                // The stored record's channel must match the requested channel.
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
                // A resident that has not traced yet has no channel file:
                // wait for one instead of treating its absence as an error.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// How many whole-channel trace reads this control plane's store has
    /// served. The store is private to this module, so a test asserting that a
    /// lifecycle path performed none reaches it through here — see
    /// `TraceStore::range_reads`.
    #[cfg(feature = "testing")]
    pub(crate) fn trace_range_reads(&self) -> u64 {
        self.store.range_reads()
    }

    /// Whether a resident's shim connection is still held. The close handler
    /// runs on the adapter thread and takes the model's gate, so a test that
    /// needs that handler to have finished waits on this rather than on a
    /// sleep — see `shims::accept`.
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
    /// needs the real thing a resident's shim connects to. Does nothing on a
    /// control plane opened through `Cp::open`, which binds no listener —
    /// see `shims::accept`.
    #[cfg(feature = "testing")]
    pub(crate) fn serve_adapter(self: Arc<Self>) -> anyhow::Result<()> {
        shims::accept(&self);
        Ok(())
    }

    /// Which models a resident said it offers, or `None` where it has said
    /// nothing — the list a switch is checked against before any harness is
    /// asked.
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

    /// Hands the daemon a message the way a shim connection does, for a test
    /// about what `on_shim_message` makes of one. Reaching past it and calling
    /// the handler directly is what let an adapter verb sit decoded and acted
    /// on by nothing while every test of the handler it should have called
    /// passed.
    #[cfg(feature = "testing")]
    pub fn deliver_shim_message(self: &Arc<Self>, msg: ShimToCp) -> anyhow::Result<()> {
        self.on_shim_message(msg, None, false)
    }

    /// Enters a registry transaction, says so, and stays in it until the
    /// caller drops the release channel. Every other writer queues behind it,
    /// which is how a test decides the order two racing writers reach the
    /// registry in. See `testing::hold_registry_lock`, its only caller.
    #[cfg(feature = "testing")]
    pub fn hold_registry(
        &self,
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) -> anyhow::Result<()> {
        self.registry.with(|_registry| {
            let _ = entered.send(());
            // `Err` is the sender being dropped, which is the release.
            let _ = release.recv();
            Ok(())
        })
    }

    /// A harness message promotes a record — unless the connection it arrived
    /// on is older than the record's current state.
    ///
    /// A stop writes `Stopped` and `state_since` together, so a connection
    /// that registered before that instant belongs to the process the stop
    /// killed, and what it says now is what it had already buffered. Believing
    /// it undoes a stop the operator watched land, and `stopped` is the state
    /// that authorizes an irreversible `forget`.
    ///
    /// Registration time is the half the lifecycle table cannot see: the table
    /// is handed an event and a state and never learns which connection the
    /// event came from. It is compared here, inside the transaction, because a
    /// check made before entering one is check-then-act against the very lock
    /// that orders the race it is about.
    ///
    /// The three states a kill leaves behind are guarded: `Stopped` and
    /// `HandedOff`, which a confirmed kill settles, and `Starting`, which a
    /// declared restart leaves for the relaunched harness to promote. A
    /// restarted `Starting` and a freshly launched one are byte-identical on
    /// the record — `apply` clears `reason` on every state write and
    /// `RestartDeclared` carries none — so the registration time is the only
    /// thing that separates them, and it is not on the record at all.
    /// [`Cp::promote_within`] carries the ordering that makes guarding it cost
    /// no first promotion, and the one assumption that rests on.
    ///
    /// Guarding a state does not freeze a record in it, because a connection
    /// that registered *after* the stamp is fresh and still promotes. That is
    /// what rescues the states no kill wrote: a resident whose peer could not
    /// be read is recorded `Stopped` while alive, and its shim's reconnect is
    /// the only thing that lifts it.
    ///
    /// Answers the state left behind and the stamp it was dated with, for the
    /// caller that has to release what was asked under it; `None` when nothing
    /// moved, whether because the rule refused or because the table did.
    pub(crate) fn promote_if_fresh(
        &self,
        model_id: &str,
        epoch: Option<u64>,
    ) -> anyhow::Result<Option<(ResidentState, u64)>> {
        let shims = &self.shims;
        self.registry
            .with(|registry| Self::promote_within(registry, shims, model_id, epoch))
    }

    /// [`Cp::promote_if_fresh`]'s rule, for a caller that is already inside a
    /// registry transaction and has its own writes to make in the same one.
    ///
    /// Reads the connection table from inside that transaction, which is the
    /// one place in this crate that does. The lock order this crate documents
    /// is registry before shims and never the reverse, and nothing `Shims`
    /// does can reach the registry, so this direction cannot close a cycle.
    ///
    /// **`shims` is a parameter, not `self.shims`, and that is the point.**
    /// An associated function taking exactly the two tables it touches states
    /// its reach in its own signature, where a reviewer reads it and a rename
    /// cannot widen it. A method would have carried the whole of `Cp` into the
    /// transaction, which is how a closure last drifted into holding state it
    /// had no business holding — `scripts/check-registry-closures.mjs` is the
    /// gate that caught that, and it cannot tell a considered exception from
    /// an accident, so this does not ask it to.
    ///
    /// **`Starting` is guarded, and the ordering is what makes that safe.**
    /// Every writer of `Starting` stamps it before anything that could
    /// register a shim under it exists: `Registry::reserve` and both
    /// `Launched` sites stamp the record and *then* call `launcher.launch`,
    /// and an interrupt's `RestartDeclared` (or the `touch_state` that stands
    /// in when the machine had no state to write) stamps before the kill that
    /// precedes the relaunch. A connection's own stamp is taken in
    /// `Shims::register`, on its first *message*, which is later still. So a
    /// fresh launch's shim compares `registered_at > state_since` and promotes
    /// as it always did; only a connection belonging to the process a restart
    /// killed compares older, and refusing that one is the point. The
    /// comparison is strict, so equal milliseconds read as fresh.
    ///
    /// **It assumes the wall clock does not step backwards** between the
    /// record's stamp and the connection's. Both come from `now_ms`, which is
    /// `SystemTime` and not monotonic, and the record is often stamped by
    /// another process. A backwards step spanning a launch would leave a live
    /// resident's row reading *starting* for the rest of its life — from
    /// `Starting`, both `Swept` and `StartupDeadlinePassed` answer `Stay` for a
    /// unit the launcher finds alive, so nothing lifts it — while its trace,
    /// its chat and its stop all go on working. Stated rather than defended,
    /// and deliberately not answered by re-asking: `registered_at` is stamped
    /// once and a `Stay` moves no `state_since`, so every re-ask compares the
    /// same two numbers, at the cost of a registry file lock and parse per
    /// message.
    fn promote_within(
        registry: &mut crate::registry::Registry,
        shims: &Shims,
        model_id: &str,
        epoch: Option<u64>,
    ) -> anyhow::Result<Option<(ResidentState, u64)>> {
        // Read in the same transaction as the write: the state being left, and
        // the stamp that dates every question asked under it. A second
        // transaction to fetch either could read one a later writer had already
        // moved.
        let left = registry.get(model_id).map(|r| (r.state, r.state_since));
        if let (Some((state, state_since)), Some(epoch)) = (left, epoch) {
            // A current epoch always has a registration time. `None` means the
            // connection has already been replaced or dropped, which is a
            // weaker claim still, so it counts as stale rather than fresh.
            let registered_at = shims.registered_at(model_id, epoch);
            let stale = matches!(
                state,
                ResidentState::Stopped | ResidentState::HandedOff | ResidentState::Starting
            ) && registered_at.is_none_or(|at| at < state_since);
            if stale {
                return Ok(None);
            }
        }
        let moved = registry.apply(model_id, &lifecycle::Event::HarnessSpoke)?;
        Ok(moved.and(left))
    }

    /// `epoch` rejects messages from a shim connection already replaced.
    fn on_shim_message(
        self: &Arc<Self>,
        msg: ShimToCp,
        epoch: Option<u64>,
        first_harness_message: bool,
    ) -> anyhow::Result<()> {
        match msg {
            // Identification is not evidence that the harness is running.
            ShimToCp::Hello { model_id } => {
                self.drain_spawn_outcome_notices(&model_id);
            }
            ShimToCp::SpawnOutcomeAck {
                model_id,
                operation_id,
            } => self.acknowledge_spawn_outcome(&model_id, &operation_id),
            ShimToCp::GrantOutcomeAck {
                model_id,
                operation_id,
            } => self.acknowledge_grant_outcome(&model_id, &operation_id),
            // Folded onto the resident's row on the way to the wire, never
            // published from here: this arrives several times inside one turn
            // on at least one harness, and a publish apiece would put a control
            // frame on the wire for every model request a resident makes.
            ShimToCp::ContextUsage {
                model_id,
                used,
                window,
                pct,
                threshold_pct,
            } => self.trace.note_context_usage(
                &model_id,
                crate::daemon::trace::ContextReading {
                    used,
                    window,
                    pct,
                    threshold_pct,
                },
            ),
            ShimToCp::CompactOutcome {
                model_id,
                nonce,
                ok,
                busy,
                detail,
            } => self.on_compact_outcome(model_id, nonce, ok, busy, detail),
            // Held in a slot and folded onto the resident's row inside the
            // publish funnel, exactly as a context reading is — but published
            // as soon as it moves rather than left for the next heartbeat.
            // This value is on the operator's screen twice, as the session's
            // own banner and as a line on the list, and a switch they just
            // asked for would otherwise take up to a whole interval to appear.
            // The report itself is cheap to repeat: one harness re-states the
            // same name every turn, and `note_harness_model` answers `false`
            // for one that changed nothing.
            ShimToCp::HarnessModelState {
                model_id,
                harness_model,
                available,
            } => {
                let changed = self.trace.note_harness_model(
                    &model_id,
                    crate::daemon::trace::HarnessModelReport {
                        harness_model,
                        available,
                    },
                );
                if changed {
                    self.publish_models_now();
                }
            }
            ShimToCp::HarnessModelOutcome {
                model_id,
                nonce,
                ok,
                busy,
                detail,
            } => self.on_harness_model_outcome(model_id, nonce, ok, busy, detail),
            ShimToCp::SessionStarted {
                model_id,
                session_id,
                authority_generation,
                authority_revision,
                resolved_sandbox,
            } => {
                // A harness reporting its session is a harness that spoke, so
                // the machine reads it as positive liveness and corrects
                // whatever the record claimed; a record already running is
                // left untouched rather than restamped. Through the
                // registration-time rule, because a process a stop has already
                // killed can still have this message buffered on its socket.
                //
                // The session id is written either way, independently of the
                // promotion rule but in the same registry transaction: it
                // names the transcript this resident was working in, which is
                // what a later pick-up or resume needs, and a stop is precisely
                // the moment that becomes worth knowing. What must not survive
                // a stop is the *state*.
                #[cfg(feature = "testing")]
                self.grant_gate_hook_for_test("session-started-before-atomic-registration");
                let shims = &self.shims;
                let authority_policy_attested = self.launcher.attests_authority_policy();
                let promoted = self.registry.with(|registry| {
                    registry.set_session_id(&model_id, &session_id)?;
                    // The registration is evidence only from the connection
                    // currently registered for this resident. In particular,
                    // a direct/test delivery with no authenticated epoch and
                    // a superseded shim can never make a policy effective.
                    if let (Some(epoch), Some(generation), Some(revision), Some(sandbox)) = (
                        epoch,
                        authority_generation.clone(),
                        authority_revision.clone(),
                        resolved_sandbox.clone(),
                    ) {
                        if authority_policy_attested
                            && shims.registered_at(&model_id, epoch).is_some()
                        {
                            registry.register_authority(
                                &model_id,
                                &generation,
                                &revision,
                                sandbox,
                            )?;
                        }
                    }
                    Self::promote_within(registry, shims, &model_id, epoch)
                })?;
                if first_harness_message {
                    if let Some((ResidentState::Starting, stamped)) = promoted {
                        self.drop_pending_approvals_asked_before(&model_id, stamped);
                    }
                    // These are the first harness message's remaining duties
                    // when the serve loop defers SessionStarted's promotion
                    // here. Keep them after the atomic registry write but
                    // before any session work can add a trace record,
                    // preserving held-period ordering.
                    self.drain_owed(&model_id);
                }
                #[cfg(feature = "testing")]
                self.grant_gate_hook_for_test("session-authority-registered");
                if let (Some(epoch), Some(generation), Some(revision), Some(sandbox)) = (
                    epoch,
                    authority_generation,
                    authority_revision,
                    resolved_sandbox,
                ) {
                    if authority_policy_attested
                        && self.shims.registered_at(&model_id, epoch).is_some()
                    {
                        self.finish_write_grant_registration(
                            &model_id,
                            &generation,
                            &revision,
                            sandbox,
                        );
                        self.drain_grant_outcome_notices(&model_id);
                    }
                }
                self.drain_spawn_outcome_notices(&model_id);
            }
            ShimToCp::Trace { model_id, record } => {
                let record = self.native_delegation_record(&model_id, record)?;
                let record = crate::trace_images::without_images(record);
                if let Err(err) = self.record_trace(&model_id, record) {
                    tracing::warn!(model_id, error = %err, "a resident's trace could not be stored");
                }
            }
            ShimToCp::NativeEvent { model_id, envelope } => {
                self.on_native_event(&model_id, envelope, epoch)?;
            }
            ShimToCp::ApprovalRequested { model_id, request } => {
                // The harness is blocked until this is answered, so a failure
                // here is not silent: `on_approval_requested` answers the
                // resident itself before returning one.
                if let Err(err) = self.on_approval_requested(model_id.clone(), *request) {
                    tracing::warn!(
                        model_id,
                        error = %err,
                        "a resident's approval request could not be put to the operator"
                    );
                }
            }
            ShimToCp::ApprovalWithdrawn {
                model_id,
                request_id,
            } => {
                // Nothing is written back to the harness: the withdrawal *is*
                // the harness speaking. `withdraw_approval` is a no-op for a
                // request that is not held, which is what makes the duplicate
                // safe — the same withdrawal can arrive once for the request
                // and again as the turn ends.
                self.withdraw_approval(&model_id, &request_id);
            }
            // The three verbs a harness whose history arrives over this socket
            // uses. Nothing is written to the trace until the period is whole:
            // see `on_held_item`.
            ShimToCp::Held {
                model_id,
                turn_id,
                item,
                at,
            } => {
                let item = if matches!(
                    item["type"].as_str(),
                    Some("subAgentActivity" | "collabAgentToolCall")
                ) {
                    let session = self.registry.with(|registry| {
                        Ok(registry
                            .get(&model_id)
                            .and_then(|r| r.session_id.clone()))
                    }).unwrap_or_else(|error| {
                        tracing::warn!(%model_id, %error, "held native delegation session unavailable");
                        None
                    });
                    let record =
                        serde_json::json!({"threadId":session,"turnId":turn_id,"item":item});
                    let typed = self.native_delegation_record(&model_id, record)?;
                    // Keep the original item ID/type and held turn/time for
                    // import cursor identity; only child payload is removed.
                    typed["raw"]["item"].clone()
                } else {
                    item
                };
                self.on_held_item(model_id, turn_id, item, at);
            }
            ShimToCp::HeldDone { model_id } => {
                self.on_held_done(&model_id);
            }
            ShimToCp::TurnCompleted { model_id, turn_id } => {
                // The bound the next import measures from, and the only
                // identity that survives the live/resumed boundary. Recorded
                // as each turn ends rather than at the end of the session,
                // because the session may not end in a way that gets to write
                // anything: a stop SIGKILLs the shim.
                if let Err(err) = self
                    .registry
                    .with(|registry| registry.set_last_seen_turn_id(&model_id, &turn_id))
                {
                    // Costs a duplicate on the next pick-up, never a loss: the
                    // turn is imported again because nothing recorded that it
                    // was watched.
                    tracing::warn!(
                        model_id,
                        turn_id,
                        error = %err,
                        "a turn this tunnel watched to its end could not be recorded as watched"
                    );
                }
                // The shim emits this only after the app-server's own
                // `turn/completed`, on the same ordered adapter stream that
                // carried every item record from that turn. Keep that causal
                // boundary in the trace too. A successfully delivered prompt
                // is recorded by another worker after its socket write; a
                // fast turn can therefore put both its reasoning records and
                // this end marker before the prompt echo. The phone needs the
                // marker to distinguish that completed turn from reasoning
                // that finished while the current turn is still working.
                if let Err(err) = self.record_marker(
                    &model_id,
                    serde_json::json!({
                        "type": "tunel",
                        "subtype": "codex_turn_completed",
                        "turn_id": turn_id,
                    }),
                ) {
                    // The import bound above still prevents history loss or a
                    // duplicate. This projection is best-effort for the same
                    // reason as the other control-plane bookkeeping markers.
                    tracing::warn!(
                        model_id,
                        error = %err,
                        "a completed Codex turn could not be marked in the trace"
                    );
                }
            }
            ShimToCp::Exited { model_id, code } => {
                let announced = self.announce_exit(&model_id, code, epoch);
                // Outside the gate `announce_exit` holds, which the drain takes
                // in turn. A clean exit is the most ordinary way a session ends
                // and it is recorded in this process, so its mark should not
                // wait on a reconciliation pass to reach the phone.
                self.drain_owed(&model_id);
                announced?;
            }
            ShimToCp::McpRequest {
                model_id,
                request_id,
                request,
            } => {
                resident_ops::handle_mcp_request(self, &model_id, epoch, &request_id, request);
            }
            ShimToCp::ResidentMessageOutcome {
                model_id,
                message_id,
                request_id,
                outcome,
            } => {
                // Disk notices use the same harness delivery path, without a
                // coordinator exchange or any launch/stop authority.
                if message_id.starts_with("disk-warning:") {
                    self.disk_notice_outcome(&model_id, &message_id, &request_id, epoch, &outcome);
                    return Ok(());
                }
                if let Err(error) = coordinator::accept_outcome(
                    self,
                    &model_id,
                    epoch,
                    &message_id,
                    &request_id,
                    outcome,
                ) {
                    tracing::debug!(model_id, message_id, error = %error, "resident message outcome ignored");
                }
            }
        }
        Ok(())
    }

    /// Records and announces a harness's report of its own clean exit.
    ///
    /// Split out of `on_shim_message` so the drain that follows can take the
    /// model's gate after this has released it.
    fn announce_exit(&self, model_id: &str, code: i32, epoch: Option<u64>) -> anyhow::Result<()> {
        // Serialize a clean exit with both local and one-shot lifecycle intent
        // so it cannot write `Stopped` through a handoff or resume.
        let gate = self.stop_gate(model_id);
        let recorded = {
            let _settling = gate.lock().expect("stop gate");
            let _lifecycle = self.resident_lifecycle_lock(model_id)?;

            // A stale epoch must not remove or stop the replacement
            // connection; see `Shims::drop_if_current`.
            if !self.shims.drop_if_current(model_id, epoch) {
                tracing::info!(
                    model_id,
                    "ignoring an exit notice from a connection this resident has already replaced"
                );
                return Ok(());
            }
            let state = self
                .registry
                .with(|registry| Ok(registry.get(model_id).map(|record| record.state)))?;
            if !matches!(
                state,
                Some(ResidentState::Running | ResidentState::Unreachable)
            ) {
                // The table deliberately ignores an exit during startup, a
                // handoff, a stop already recorded, or reconfiguration.
                return Ok(());
            }
            let recorded = self
                .apply_confirmed_owner_outcome(
                    model_id,
                    &lifecycle::Event::HarnessExited,
                    crate::native::NativeOwnerLifecycleOutcome::Failed,
                )?
                .is_some();
            if recorded {
                // The harness reported its own exit, so anything it was
                // waiting on died with it. A mere connection close is weaker:
                // the shim may simply be redialling.
                self.drop_pending_approvals(model_id);
            }
            recorded
        };
        if !recorded {
            return Ok(());
        }
        // A code, because the harness reported one. The other end of this
        // session — a connection closing with nothing said — has none, and
        // sends the explicit null [`ResidentExited::code`] is an `Option` for.
        self.publish(frame(
            "control",
            Some(model_id),
            RESIDENT_EXITED,
            ResidentExited {
                model_id: model_id.to_string(),
                code: Some(code),
            }
            .to_body(),
        ))?;
        // No push here: the `exited` mark this transition owed carries it, and
        // the drain that follows writes the two together, once.
        Ok(())
    }

    /// Polls briefly because a connection close may precede systemd's
    /// transition from deactivating to positively gone, then reports what it
    /// last saw. A unit that is still alive and one that could not be read are
    /// different facts about a resident and lead to different states.
    fn liveness_after_close(&self, unit: &str) -> Liveness {
        let deadline = std::time::Instant::now() + LOST_RESIDENT_DEADLINE;
        loop {
            let last = self.launcher.liveness(unit);
            if last == Liveness::Gone || std::time::Instant::now() >= deadline || self.stopping() {
                return last;
            }
            std::thread::sleep(LIVENESS_POLL);
        }
    }

    /// Reconciles every record against what the launcher can see.
    ///
    /// Driven by `reconcile_loop` on its own thread, first pass immediately at
    /// startup and every `RECONCILE_INTERVAL` after, because a resident that
    /// dies in a way nothing observes — an unconfirmed kill that really landed,
    /// a harness that outlived its shim — otherwise keeps a row claiming it is
    /// running until the control plane is next restarted.
    ///
    /// Records are aged by `state_since` rather than by when the resident last
    /// spoke: a working resident refreshes the latter, so a state written and
    /// then abandoned would look freshly written for as long as the resident
    /// stayed busy.
    ///
    /// The probe is taken outside the registry lock, so the write re-reads and
    /// requires the same `(state, state_since)` pair: anything that landed
    /// while this was probing has stronger evidence and must win.
    pub(crate) fn reconcile_records(&self) {
        if let Err(error) = self.reconcile_owner_hard_stop_intents() {
            tracing::warn!(error = %error, "could not reconcile owner hard Stop intents");
        }
        #[cfg(feature = "testing")]
        self.owner_intent_recovery_for_test();
        if let Err(error) = self.reconcile_native_owner_lifecycle_debts() {
            tracing::warn!(error = %error, "could not reconcile native owner lifecycle effects");
        }
        if let Err(error) = self.reconcile_native_cancel_settlements() {
            tracing::warn!(error = %error, "could not reconcile native cancellation settlements");
        }
        if let Err(error) = self.reconcile_retirements() {
            tracing::warn!(error = %error, "could not reconcile resident retirements");
        }
        if let Err(error) = self.reconcile_coordinator_messages() {
            tracing::warn!(error = %error, "could not reconcile coordinator messages");
        }
        // Blocking, unlike the heartbeat's own registry work: this is not on
        // the thread the phone's kill-switch signal rides, so waiting for
        // another writer delays nothing that is watched. Declining to wait
        // would cost a whole interval — the boot pass that reconciles inherited
        // claims included — where the heartbeat only ever loses a tick.
        let candidates = self.registry.with(|registry| {
            Ok(registry
                .list()
                .into_iter()
                .filter(|r| {
                    if r.execution.kind != proto::payload::ExecutionKind::Independent {
                        return false;
                    }
                    // A launch in flight is what needs the long window: a
                    // one-shot `tunel-cp start` in another process registers
                    // `Starting` before it launches, so a pass with no window
                    // would answer for a resident whose unit does not exist
                    // yet. Every other state was written by an operation that
                    // finishes in seconds and still needs a window — a kill
                    // between its declaration and its confirmation must not be
                    // read as a handover nothing came back for — but a short
                    // one, or an inherited row goes on claiming a resident is
                    // running for a minute after the process that wrote it
                    // died.
                    let window = if r.state == ResidentState::Starting {
                        STARTUP_DEADLINE_MS
                    } else {
                        SETTLE_DEADLINE_MS
                    };
                    now_ms().saturating_sub(r.state_since) > window
                })
                .map(|r| {
                    (
                        r.model_id.clone(),
                        r.unit.clone(),
                        r.state,
                        r.state_since,
                        r.reason.is_some(),
                    )
                })
                .collect::<Vec<_>>())
        });
        let candidates = match candidates {
            Ok(candidates) => candidates,
            Err(err) => {
                tracing::warn!(error = %err, "the registry could not be read for reconciliation");
                return;
            }
        };
        for (model_id, unit, state, state_since, explained) in candidates {
            // A connected shim is stronger evidence than any launcher probe,
            // and belongs to the machine as a harness that spoke. Never nested
            // inside a registry transaction: the lock order is registry then
            // shims, never the reverse.
            //
            // Deliberately without the generation re-read the probe branch
            // makes below. Nothing was waited on, so there is no window for
            // another writer to have landed in, and the evidence does not go
            // stale the way a probe's does: a shim connected now outranks
            // whatever a concurrent writer decided from a record.
            if self.shims.is_connected(&model_id) {
                // `HandingOff` is the one state a connection is not read as a
                // harness speaking in. The table refuses that promotion because
                // a harness speaking inside a declared kill's window is the
                // process the kill is aimed at — but this pass only ever
                // reaches a record whose state has sat untouched past the
                // settle deadline, so the kill is not in flight; it was
                // declared by a process that then died. A shim still connected
                // is the sweep's own evidence that the resident is alive, which
                // is exactly the event the probe below would raise if a probe
                // could see a connection.
                let observed = if state == ResidentState::HandingOff {
                    lifecycle::Event::Swept {
                        liveness: Liveness::Alive,
                    }
                } else {
                    lifecycle::Event::HarnessSpoke
                };
                let gate = self.stop_gate(&model_id);
                let _local = gate.lock().expect("resident lifecycle gate");
                let _lifecycle = match self.resident_lifecycle_lock(&model_id) {
                    Ok(lock) => lock,
                    Err(err) => {
                        tracing::warn!(model_id, error = %err, "could not claim lifecycle during reconciliation");
                        continue;
                    }
                };
                match self.reconcile_owner_hard_stop_intent_locked(&model_id) {
                    Ok(OwnerHardStopIntentResolution::NoIntent) => {}
                    Ok(
                        OwnerHardStopIntentResolution::Handled
                        | OwnerHardStopIntentResolution::GoneCommitted,
                    ) => continue,
                    Err(err) => {
                        tracing::warn!(
                            model_id,
                            error = %err,
                            "a hard Stop intent could not be resolved before shim promotion"
                        );
                        continue;
                    }
                }
                if !self.shims.is_connected(&model_id) {
                    continue;
                }
                let wrote = self.registry.with(|registry| {
                    let unchanged = registry
                        .get(&model_id)
                        .is_some_and(|r| r.state == state && r.state_since == state_since);
                    if !unchanged {
                        return Ok(None);
                    }
                    registry.apply(&model_id, &observed)
                });
                if let Err(err) = wrote {
                    tracing::warn!(
                        model_id,
                        error = %err,
                        "a record contradicted by a connected shim could not be corrected"
                    );
                }
                continue;
            }
            let liveness = self.launcher.liveness(&unit);
            let gate = self.stop_gate(&model_id);
            let _local = gate.lock().expect("resident lifecycle gate");
            let _lifecycle = match self.resident_lifecycle_lock(&model_id) {
                Ok(lock) => lock,
                Err(err) => {
                    tracing::warn!(model_id, error = %err, "could not claim lifecycle during reconciliation");
                    continue;
                }
            };
            match self.reconcile_owner_hard_stop_intent_locked(&model_id) {
                Ok(OwnerHardStopIntentResolution::NoIntent) => {}
                Ok(
                    OwnerHardStopIntentResolution::Handled
                    | OwnerHardStopIntentResolution::GoneCommitted,
                ) => continue,
                Err(err) => {
                    tracing::warn!(
                        model_id,
                        error = %err,
                        "a hard Stop intent could not be resolved before sweep interpretation"
                    );
                    continue;
                }
            }
            // Require the same generation after the unlocked probe. Any
            // lifecycle writer in this process or a one-shot CLI must either
            // precede this claim or wait until this decision is durable.
            let unchanged = self.registry.with(|registry| {
                Ok(registry
                    .get(&model_id)
                    .is_some_and(|r| r.state == state && r.state_since == state_since))
            });
            if !matches!(unchanged, Ok(true)) || self.shims.is_connected(&model_id) {
                continue;
            }
            // A unit still part-way through dying this long after its state
            // was written is one whose processes are still there, and the row
            // is owed the settling note rather than a pill that will not move.
            if liveness != Liveness::Gone && self.launcher.is_deactivating(&unit) {
                self.trace.note_settling(&model_id, SETTLING_NOTE);
            } else {
                self.trace.clear_settling(&model_id);
            }
            let owner_outcome = if liveness != Liveness::Gone {
                None
            } else if matches!(state, ResidentState::HandingOff | ResidentState::HandedOff) {
                Some(crate::native::NativeOwnerLifecycleOutcome::HandedOff)
            } else {
                Some(crate::native::NativeOwnerLifecycleOutcome::Failed)
            };
            let observed = if liveness == Liveness::Gone
                && !explained
                && self
                    .launcher
                    .oom_killed(&unit, state_since.saturating_sub(OOM_LOOKBACK_MS))
            {
                lifecycle::Event::KilledAtLimit
            } else if state == ResidentState::Starting {
                lifecycle::Event::StartupDeadlinePassed { liveness }
            } else {
                lifecycle::Event::Swept { liveness }
            };
            let wrote = match owner_outcome {
                Some(outcome) => self.apply_confirmed_owner_outcome(&model_id, &observed, outcome),
                None => self
                    .registry
                    .with(|registry| registry.apply(&model_id, &observed)),
            };
            match wrote {
                Ok(Some(now)) => {
                    // A pass that writes `Stopped` has the same evidence a
                    // confirmed kill has: the launcher says the unit is gone.
                    // Anything the resident was waiting on died with it, and
                    // releasing it here is what keeps the sweep from writing an
                    // `expired` outcome for a question nothing was ever told —
                    // including a question carried across a restart whose
                    // resident did not come back. Silently, like every other
                    // release for a resident confirmed down and unlike the
                    // sweep's own: the record exists to withdraw the phone's
                    // Allow and Decline, and a stopped record has already
                    // withdrawn them. See `drop_pending_approvals`.
                    //
                    // `Unreachable` releases nothing: absence of evidence is
                    // not death, and a harness that is still there can still be
                    // answered.
                    if now == ResidentState::Stopped {
                        self.drop_pending_approvals(&model_id);
                    }
                    tracing::info!(
                        model_id,
                        unit = %unit,
                        was = state.as_wire(),
                        now = now.as_wire(),
                        "a record was reconciled against what the launcher can see"
                    )
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(model_id, error = %err, "a record could not be reconciled")
                }
            }
        }
        if let Err(error) = self.reconcile_native_cancel_settlements() {
            tracing::warn!(error = %error, "native cancellation settlement remains owed after lifecycle reconciliation");
        }
    }

    /// Annotates an unverified connection claim only when the record remains
    /// `Starting` and its unit is positively gone. `Unknown` changes nothing.
    ///
    /// The two checks here are the evidence `ConnectionRefused` may only be
    /// raised on, and the launcher probe is why they cannot move inside the
    /// registry transaction — it is a subprocess, and the file lock is the
    /// only ordering shared with one-shot CLI processes. The state check is
    /// therefore a cheap pre-filter that saves the probe, and the authoritative
    /// one is the event's own `Starting` arm, evaluated under the lock: a
    /// handoff or a replacement launch landing while the probe ran now wins,
    /// where the read-then-write this replaced would have overwritten it.
    pub(crate) fn note_refused_connection(&self, model_id: &str) {
        let Some(rec) = self.record(model_id) else {
            return;
        };
        if rec.state != ResidentState::Starting {
            return;
        }
        if self.launcher.liveness(&rec.unit) != Liveness::Gone {
            return;
        }
        let gate = self.stop_gate(model_id);
        let wrote = {
            let _local = gate.lock().expect("resident lifecycle gate");
            let _lifecycle = match self.resident_lifecycle_lock(model_id) {
                Ok(lock) => lock,
                Err(err) => {
                    tracing::warn!(model_id, error = %err, "could not claim lifecycle after a refused connection");
                    return;
                }
            };
            let unchanged = self.registry.with(|registry| {
                Ok(registry.get(model_id).is_some_and(|current| {
                    current.state == ResidentState::Starting
                        && current.state_since == rec.state_since
                }))
            });
            if !matches!(unchanged, Ok(true)) {
                return;
            }
            self.apply_confirmed_owner_outcome(
                model_id,
                &lifecycle::Event::ConnectionRefused,
                crate::native::NativeOwnerLifecycleOutcome::Failed,
            )
            .map(|_| ())
        };
        if let Err(err) = wrote {
            tracing::warn!(model_id, error = %err, "could not record a refused connection");
        }
        // The refusal's own account rides the mark this queued, and it exists
        // nowhere else in the trace: no state word says why a launch that never
        // connected was disbelieved rather than merely lost.
        self.drain_owed(model_id);
    }

    /// One reconciliation pass over a registry as the running daemon would see
    /// it, for a test that drives the pass instead of waiting out its loop.
    ///
    /// Deliberately does *not* also drain the marks the pass may have queued,
    /// unlike `reconcile_loop`'s own pass: this method's many existing callers
    /// build their control plane with `Cp::open`, to test `reconcile_records`'s
    /// sweep behaviour with nothing about the trace in view, and `drain_owed`
    /// declines to run on an unbound `Cp` anyway. `drain_marks_once`, below, is
    /// the dedicated entry point for the drain itself.
    #[cfg(feature = "testing")]
    pub(crate) fn reconcile_once(&self) {
        // Folded first, as the heartbeat does on its own thread: trace activity
        // is held in memory while records stream, so without this a record
        // reads as it stood before the resident last spoke.
        let trace = &self.trace;
        let _ = self.registry.with(|registry| trace.fold_activity(registry));
        // Launcher probing must remain outside the registry transaction.
        self.reconcile_records();
    }

    /// The drain half of `reconcile_loop`'s own pass, driven on its own rather
    /// than folded into `reconcile_once` — see that method's doc comment for
    /// why. For a test of the drain itself: a `Cp` built with
    /// `Cp::new`/`.bind()`, matching the shape it only ever actually runs
    /// under.
    ///
    /// Named for the marks and pays every debt a record carries, the held period
    /// a one-shot pick-up recorded included — the pass it stands in for is
    /// `drain_all_owed`, and a test of "a daemon comes along later" wants all of
    /// it rather than half.
    #[cfg(feature = "testing")]
    pub(crate) fn drain_marks_once(&self) {
        self.drain_all_owed();
    }

    /// The per-model drain — marks and any held period owed — for a test that
    /// wants exactly one model's debts paid rather than a whole pass.
    #[cfg(feature = "testing")]
    pub(crate) fn drain_marks_for(&self, model_id: &str) {
        self.drain_owed(model_id);
    }

    /// Publishes the independent watch/stop liveness signal until daemon
    /// shutdown, surviving tunnel-link replacement.
    ///
    /// **Nothing on this thread parses anything, and that is deliberate.**
    /// Both bodies published here are *built* from their declared types —
    /// [`Heartbeat`] and [`Activity`] — and neither is read back against one.
    /// The difference is not stylistic: a construction cannot fail, and a
    /// check can. What proves the kill switch is still there is that the frame
    /// arrived, not what it said, so a validation that could reject a beat on
    /// this thread would take the phone's "kill switch may be down" warning
    /// with it, and nothing would go red.
    ///
    /// The map arrives already typed from `Registry::models_body` and is
    /// annotated, still typed, by `Trace::with_pending_approval_counts`; it is
    /// serialized once at the point of publication. `Trace::publish_models_now`
    /// — the other publisher, off this thread — composes it the same way, so
    /// there is one shape and no path that types only half of it.
    fn beat(&self) {
        while !self.stopping() {
            if let Err(err) = self.publish(frame(
                "control",
                None,
                HEARTBEAT,
                Heartbeat { t: now_ms() }.to_body(),
            )) {
                tracing::warn!(error = %err, "failed to publish a heartbeat");
            }
            // Fold trace activity before publishing the current map.
            let trace = &self.trace;
            let map = self.registry.try_with(|registry| {
                if let Err(err) = trace.fold_activity(registry) {
                    tracing::warn!(error = %err, "could not record trace activity");
                }
                Ok(registry.models_body())
            });
            match map {
                Ok(Some(map)) => {
                    let counts = self.approvals.pending_approval_counts();
                    let map = self.trace.with_pending_approval_counts(map, &counts);
                    if let Err(err) = self.publish_models_if_changed(map) {
                        tracing::warn!(error = %err, "failed to publish the activity map");
                    }
                }
                Ok(None) => {
                    tracing::debug!("the registry was busy; the activity map waits a tick")
                }
                Err(err) => tracing::warn!(error = %err, "could not read the registry"),
            }
            // Shutdown-aware wait prevents heartbeat interval from delaying join.
            self.park(Duration::from_millis(self.cfg.heartbeat_ms));
        }
    }

    /// Reconciles on its own cadence, on its own thread, until shutdown.
    ///
    /// Never on the heartbeat's. A pass probes the launcher once per record it
    /// examines, each bounded by the launcher's own deadline rather than by
    /// anything here, and writes what it concludes through a blocking registry
    /// transaction. Run in line with the heartbeat, a handful of unresponsive
    /// units would push the interval past the point where the phone reports
    /// that the kill switch may be down — and a user manager too slow to answer
    /// is precisely when that is the wrong thing to tell an operator reaching
    /// for it.
    ///
    /// The first pass runs immediately, which is what reconciles the claims
    /// inherited from whatever ran before this process.
    ///
    /// The approval sweep rides here for the same reason and not on the
    /// heartbeat: expiring a request writes the trace store and a shim socket
    /// per request, and a resident that has stopped reading its own stdin would
    /// otherwise spend the heartbeat's budget. Its window is fifteen minutes,
    /// so this thread's cadence is ample resolution.
    ///
    /// **The park between passes is sliced, and each slice looks at the
    /// registry file.** A one-shot CLI process writes what a transition owes
    /// the trace *after* its kill, which is after the daemon's own
    /// socket-close drain has already looked and found nothing — so without
    /// this the mark waits out a whole interval and the conversation explains a
    /// row that changed half a minute ago. What a changed file triggers is
    /// `drain_all_owed` and nothing else: `reconcile_records` costs a launcher
    /// probe per record and keeps `RECONCILE_INTERVAL`, which is the whole
    /// reason it is on this thread rather than the heartbeat's. The lock order
    /// is unchanged — this is the same drain, from the same thread, that ends
    /// every pass.
    fn reconcile_loop(&self) {
        // A debug build may also look for found Claude Code processes between
        // passes; a release build looks once per pass and nothing else.
        let found_every = found::found_scan_every(
            cfg!(debug_assertions),
            std::env::var(found::TEST_ONLY_FOUND_SCAN_MS_ENV)
                .ok()
                .as_deref(),
        );
        while !self.stopping() {
            self.reconcile_records();
            // After the sweep, so a resident it just found stopped shows no
            // found rows in the same pass.
            self.refresh_found_processes();
            self.retry_write_grant_work();
            self.sweep_expired_approvals();
            self.sweep_expired_compacts();
            self.sweep_expired_harness_models();
            // Last in the pass, so a mark this pass's own sweep just queued is
            // written in the same pass rather than an interval later. The first
            // pass runs immediately, which is what discharges everything a
            // one-shot CLI left owing — and everything a previous daemon was
            // still holding when it went down.
            self.drain_all_owed();
            self.apps.tick();
            // Taken after the pass, so the pass's own writes — the drain's
            // above all — are already accounted for and the watch below starts
            // from what this thread itself left behind.
            let mut seen = self.registry_stamp();
            // A monotonic deadline rather than a countdown of slices: `park` is
            // a condvar wait, so a spurious wake would otherwise shorten the
            // interval every time it happened, and the sweep's cadence is the
            // one thing this must not change.
            let until = Instant::now() + RECONCILE_INTERVAL;
            let mut found_due = found_every.map(|every| Instant::now() + every);
            loop {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() || self.stopping() {
                    break;
                }
                let mut slice = REGISTRY_WATCH_SLICE.min(left);
                if let Some(due) = found_due {
                    slice = slice.min(due.saturating_duration_since(Instant::now()));
                }
                self.park(slice);
                if self.stopping() {
                    break;
                }
                // An app whose opener stayed away past the grace stops within
                // one slice of it, not one pass.
                self.apps.tick();
                if let (Some(due), Some(every)) = (found_due, found_every) {
                    if Instant::now() >= due {
                        self.refresh_found_processes();
                        found_due = Some(Instant::now() + every);
                    }
                }
                let now = self.registry_stamp();
                if now == seen {
                    continue;
                }
                // Recorded before the drain, not after it: the drain strikes
                // what it paid off the records, which moves the file again, and
                // reading the stamp afterwards would swallow anything a third
                // process wrote while this drain was running. The cost of
                // recording it first is one further pass that finds nothing
                // owed, which converges.
                seen = now;
                self.drain_all_owed();
            }
        }
    }

    /// Redials until shutdown so tunnel restart cannot permanently sever the
    /// heartbeat and stop control path, and drains what is queued when the
    /// daemon is asked to stop.
    ///
    /// **The signal handler is installed here** rather than by the binary,
    /// because this is where the `Arc<Cp>` a shutdown has to be raised on
    /// exists at all: `run` consumes the `Cp` it was given.
    ///
    /// **The link loop runs on a thread of its own, and this one waits for the
    /// signal.** It cannot be the other way round: `link::serve` blocks
    /// reading a connected `tunneld`, and no flag reaches a blocking read — so
    /// a `run` that waited on the link loop would answer a restart only once
    /// `tunneld` went down too, and a `systemctl --user restart tunel-cp` on
    /// its own would sit out systemd's whole stop timeout before being killed.
    /// A link loop that ends of its own accord still ends the daemon: the
    /// guard beside it wakes this thread, panic or not.
    ///
    /// What the wait costs a restart, worst case: the current reconciliation
    /// pass (a launcher probe per record, each bounded by the launcher's own
    /// deadline), then one file rewrite per channel the eviction queue is
    /// holding, each bounded by `trace_cap_bytes`. Neither unit sets
    /// `TimeoutStopSec`, so systemd's default of 90 seconds is the ceiling
    /// over all of it, and a second SIGTERM ends the process outright — the
    /// handler is one-shot (`SA_RESETHAND`), so the second delivery finds the
    /// default disposition.
    pub fn run(self) -> anyhow::Result<()> {
        if !self.shims.is_bound() {
            // One-shot construction has no adapter listener and cannot serve.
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
        // Read before the shutdown below sets the flag: after it, "the link
        // loop stopped because it was told to" and "the link loop stopped on
        // its own" are indistinguishable.
        let ended_on_its_own = link_ended.load(Ordering::SeqCst) && !me.stopping();

        me.shutdown();
        for handle in loops {
            let _ = handle.join();
        }
        // After the loops and not before: the heartbeat appends to `control`,
        // so a store closed while it was still running would leave the very
        // eviction this exists to finish queued behind the join.
        me.store.close();

        if ended_on_its_own {
            anyhow::bail!("the tunnel link loop ended; the control plane cannot serve without it");
        }
        Ok(())
    }

    /// Starts everything a running daemon holds besides its link: the adapter
    /// accept loop, the heartbeat, and reconciliation.
    ///
    /// Separated from [`run`](Self::run) so a test can start exactly what
    /// production starts — the reconciliation loop's own immediate first pass
    /// included, which is where marks owed by processes that have since exited
    /// are discharged — while keeping the handle it needs to shut them down.
    ///
    /// The accept loop is not returned: it blocks in `listener.incoming()` and
    /// is never joined.
    fn spawn_loops(self: &Arc<Self>) -> Vec<std::thread::JoinHandle<()>> {
        let accepter = self.clone();
        std::thread::spawn(move || shims::accept(&accepter));
        let beater = self.clone();
        let beat = std::thread::spawn(move || beater.beat());
        // Inherited claims are reconciled by this loop's own first pass rather
        // than before the accepter binds: that pass probes the launcher once
        // per record, and running it first would hold every resident's socket
        // closed for as long as an unresponsive manager took to answer.
        let reconciler = self.clone();
        let reconcile = std::thread::spawn(move || reconciler.reconcile_loop());
        let dictation = self.clone();
        let dictation = std::thread::spawn(move || dictation::dial_loop(&dictation));
        let disk = self.clone();
        let disk = std::thread::spawn(move || disk.disk_loop());
        vec![beat, reconcile, dictation, disk]
    }

    /// Starts the daemon's own loops on a control plane a test still holds, so
    /// it can assert on what the immediate first reconciliation pass does and
    /// then shut them down. Production reaches the same loops through
    /// [`run`](Self::run).
    #[cfg(feature = "testing")]
    pub(crate) fn spawn_daemon_loops(self: &Arc<Self>) {
        let _ = self.spawn_loops();
    }

    /// Handles one message from the tunnel link. The full dispatch — the
    /// `frame.kind` arms, their worker spawns, and the acknowledgement
    /// vocabulary they publish — lives in `commands.rs`; this stays on `Cp`
    /// only because `link.rs`'s `serve` calls it by this name.
    fn on_tunnel_message(self: &Arc<Self>, msg: TunToCp) -> anyhow::Result<()> {
        commands::dispatch(self, msg)
    }
}

/// The command that opens a session at a keyboard, per harness.
///
/// This is what `tunel-cp handoff` prints and what its refusal names, and the
/// operator types it — so the two must be written together, or the failure path
/// sends them to a harness that has never heard of the id.
///
/// **`codex resume <id>` is an assumption, not a measured fact.** The id is
/// settled: `thread.id` and `thread.sessionId` are the same string on a
/// persisted thread, so what the registry stores is what `codex resume` takes
/// as its first positional argument. What nothing has yet shown is that `codex
/// resume` accepts it at all; this is the first place that will be felt.
///
/// Exhaustive, with no catch-all arm, so a third harness has to answer here.
///
/// A resident on another provider names it and its model, or the keyboard
/// would reopen the thread on the harness's own backend and default model.
pub(crate) fn resume_command(
    harness: Harness,
    provider: Option<proto::harness::Provider>,
    harness_model: Option<&str>,
    session_id: &str,
) -> String {
    let mut line = match harness {
        Harness::ClaudeCode => format!("claude --resume {session_id}"),
        Harness::Codex => format!("codex resume {session_id}"),
    };
    if let Some(provider) = provider {
        line.push_str(&format!(" -c model_provider={}", provider.as_str()));
        if let Some(model) = harness_model {
            line.push_str(&format!(" -m {}", shell_word(model)));
        }
    }
    line
}

/// One argument as a shell reads it: as it is when it needs no quoting, in
/// single quotes otherwise. The operator types the line, so a model name with
/// a space or a quote must still reach the harness as one argument.
fn shell_word(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:/@+=".contains(c));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// What a launch's provider and model mean, or the clause it is refused with.
///
/// The provider arrives as a word, so a word this build does not know reaches
/// here and is refused with a reason rather than failing to parse upstream.
/// Which harness and provider make a row is [`launch_models::row_for`]'s
/// alone, the same reading a `launch_models` ask gets. A model with no
/// provider is kept as named; one that is blank is no model.
fn launch_provider<'a>(
    harness: Harness,
    model: LaunchModel<'a>,
) -> anyhow::Result<(crate::launch_models::LaunchRow, Option<&'a str>)> {
    let harness_model = model.harness_model.filter(|m| !m.trim().is_empty());
    let Some(row) = launch_models::row_for(harness, model.provider) else {
        return Err(anyhow::anyhow!(
            "provider {:?} cannot serve a {} launch",
            model.provider.unwrap_or_default(),
            harness.as_str()
        )
        .context(launch_refusal::BAD_PROVIDER));
    };
    if let (Some(provider), None) = (row.provider, harness_model) {
        return Err(
            anyhow::anyhow!("a launch on {} named no model", provider.as_str())
                .context(launch_refusal::NO_MODEL),
        );
    }
    Ok((row, harness_model))
}

/// Which processes a caller is willing to read as a holder.
///
/// Named by the caller at every call site rather than defaulted, so the wider
/// rule cannot be handed to a new caller by an edit that changes nothing
/// visible. The wide variant carries the two facts clause (b) needs, so it
/// cannot be asked for without them.
#[derive(Debug, Clone, Copy)]
pub enum HolderRule<'a> {
    /// Clause (a) alone: only a process that names the session id.
    IdNamed,
    /// Clauses (a) and (b): also a Codex resume that names no thread at all,
    /// running in this resident's directory. See [`session_in_use`] for what
    /// that clause can get wrong, and in which direction.
    IdNamedOrUntargetedResume { harness: Harness, dir: &'a Path },
}

/// Whether a live harness holds this session's transcript.
///
/// Reads `/proc` directly rather than matching a pattern against whole command
/// lines: `argv[0]`'s file name must be the harness this control plane
/// launches, and then one of two clauses must hold. A substring match over
/// joined command lines answers "held" for a grep, an editor or a log tail that
/// merely names the session, and a session nothing is writing then cannot be
/// picked up.
///
/// **(a) The id is named** — the session id appears as one whole argument.
/// Every caller gets this clause, and its failure is one-sided: a harness
/// invoked with a hidden or rewritten command line is undetectable, so it may
/// answer "free" for a session that is held. Clause (a) never invents a holder.
///
/// **(b) A resume that names no thread, in this resident's directory** — Codex
/// only, and only for [`HolderRule::IdNamedOrUntargetedResume`]: `argv`
/// contains `resume`, no argument is UUID-shaped, and `/proc/<pid>/cwd`
/// resolves to the resident's directory. `codex resume` reached through its
/// picker and `codex resume --last` put no thread id in argv at all, which is
/// why clause (a) cannot see them. A Codex thread id is a UUID, as measured on 24 August 2026, so an
/// argument of that shape is read as a thread having been named; a thread that
/// was named and is not this session's belongs to somebody else, and clause (a)
/// has already answered for one that is.
///
/// **Clause (b) is one-sided in the other direction: it can invent a holder.**
/// A `codex resume --last` in that directory may be sitting on a different
/// thread, and an open picker is holding nothing at all. So it is offered only
/// to a caller that prefers a false "in use" to a false "free" — a deletion
/// that cannot be undone — and never to one where a wrong refusal is friction
/// with no visible cause.
///
/// **What clause (b) does not settle**, listed here so it is not read as
/// protection: a `codex resume` started in one directory and `cd`-ed into
/// another, a picker opened on a thread belonging to a different directory, a
/// directory renamed after the resident was launched, a Codex behind a wrapper
/// whose `argv[0]` is not the configured binary, any harness with a rewritten
/// command line, and a resume under another account, whose `cwd` link this
/// process may not read at all. Nothing here distinguishes those cases, and
/// each can be read the wrong way round. **This narrows the window on an
/// irreversible deletion; it does not close it.**
pub fn session_in_use(session_id: &str, harness_bin: &Path, rule: HolderRule<'_>) -> bool {
    let Some(harness_name) = harness_bin.file_name() else {
        return false;
    };
    // Resolved once, before the scan: clause (b) compares resolved paths, so a
    // symlinked working directory names the same place as the `cwd` link a
    // process reports. A directory that cannot be resolved leaves clause (a)
    // as the whole rule rather than matching everything or nothing.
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
        // Only the numeric entries are processes; the rest of /proc is not one.
        if entry.file_name().to_string_lossy().parse::<u32>().is_err() {
            continue;
        }
        // A process that exits between the listing and the read is not a
        // holder, and an unreadable one is not evidence of anything.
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
        // `app-server` is how this control plane runs its own Codex residents,
        // and it resumes over JSON-RPC rather than argv — so requiring the
        // resume verb here is what keeps the tunnel's own resident, whose cwd
        // is exactly this directory, from being read as a second writer on
        // every pick-up and every forget.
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

/// Orders `model_ids` deepest-first by `parent_id` ancestry in `parents`,
/// keeping request order among equal depths. An id absent from the snapshot
/// has depth zero, and a cycle ends the walk rather than looping.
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
/// Shape only — five hyphen-separated hexadecimal groups of 8-4-4-4-12 — with
/// no version or variant test. What is measured is that a Codex thread id is a
/// UUID and that `thread.id` and `thread.sessionId` are the same string on a
/// persisted thread; which UUID version a future build mints is not, so a
/// stricter test here would be a claim nothing has established.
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
