//! One command a resident asks to run as root, approved on the phone with
//! the deploy key, and run as one fixed transient system unit.
//!
//! ## The slot
//!
//! There is one [`RootSlot`], behind its own mutex (never the cross-socket
//! gate deploys use). Its states:
//!
//! ```text
//! Empty ──register──▶ Pending{record, deadline, caller}
//! Pending ──caller hangs up / expiry / decline──▶ Empty   (Withdrawn / Expired / Declined)
//! Pending ──verified approval──▶ Running{id}               (atomic, under the slot lock)
//! Running ──the unit ends──▶ Empty                         (Ran{exit_code})
//! ```
//!
//! Taking `Running` publishes a `running` result at once, and a new card
//! connection is offered it for as long as the command runs
//! ([`RootSlot::running_result`]), so an approved card reads as running on
//! every phone, a reloaded one included, until the final result replaces it.
//!
//! A request while the slot is not empty, or while the unit is active, is
//! answered `busy`. The approval rechecks, under the slot lock, that the id
//! still names the pending request, that the caller is still connected, that
//! the card has not expired and that the id was never used, and only then
//! marks it used and moves to `Running`.
//!
//! ## Exclusion with deploys
//!
//! No lock is held across a run. A root approval refuses if the cross-socket
//! gate is held (a deploy is installing) or `watchdog.json` exists, and takes
//! `Running` while holding a `try_lock` of that gate for the instant of the
//! transition only. A deploy approval refuses while the slot is `Running` or
//! the unit is active ([`RootSlot::blocks_install`]): the slot covers the
//! instant between taking `Running` and the unit starting, the unit covers an
//! updater restart. Commits and the watchdog's recovery never wait on a root
//! command.
//!
//! ## Why a transient unit
//!
//! The updater runs inside its own hardened service (no network, a
//! read-only system, a narrow capability set), and a child it executed would
//! inherit all of that. `systemd-run` asks PID 1 for a fresh unit instead.
//! Its name is fixed, so systemd itself refuses a second start while one is
//! active, and an updater that restarts mid-run still sees it.
//!
//! ## What the phone signs
//!
//! [`proto::update::root_inner_string`] over the request id, the argument
//! list and the folder, under the deploy key. [`verify_root`] builds that
//! string from this daemon's own record of the request, never from anything
//! in the phone's payload.

use std::collections::HashSet;
use std::os::unix::io::AsRawFd as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::broadcast;

use proto::action::{RootDecision, SignedAction};
use proto::update::{root_inner_string, RootCard, RootOutcome, RootResult, UpdaterToTun};

use crate::store::{LogEntry, LogEvent, Store};
use crate::verify::{self, VerifyError};

/// The fixed name of the transient unit a root command runs in.
pub const ROOT_COMMAND_UNIT: &str = "tunel-root-command";

/// How much of each of stdout and stderr is kept. The rest is read and
/// dropped, so a chatty command never blocks on a full pipe.
pub const ROOT_OUTPUT_CAP: usize = 64 * 1024;

/// The wall-clock ceiling on one root command (`RuntimeMaxSec=`).
pub const ROOT_COMMAND_LIMIT: Duration = Duration::from_secs(30 * 60);

/// The file, in the updater's store directory (`--store`, by default the
/// unit's `StateDirectory`: on disk, 0700, root), the root command's
/// standard output is written to. The unit writes it itself, so what the
/// command printed does not depend on the `systemd-run` client staying
/// alive. On disk rather than under memory-backed `/run`, so a command that
/// prints without bound is held back by disk and the time limit, not by
/// memory. The next run truncates it; nothing removes it.
pub const ROOT_STDOUT_FILE: &str = "root-stdout";
/// The file in the store directory the root command's standard error is
/// written to. See [`ROOT_STDOUT_FILE`].
pub const ROOT_STDERR_FILE: &str = "root-stderr";

/// How long `systemctl show` may take before the answer counts as unknown.
const ACTIVE_PROBE_LIMIT: Duration = Duration::from_secs(10);

/// How far past the unit's own ceiling the `systemd-run` client may run
/// before it is killed. The unit is stopped by `RuntimeMaxSec`; this only
/// bounds a client that never returns.
const CLIENT_MARGIN: Duration = Duration::from_secs(60);

/// How often a held caller is checked for a hang-up and its card for expiry.
pub const LIVENESS_TICK: Duration = Duration::from_millis(100);

/// How often a capturing child is checked for having exited.
const CHILD_POLL: Duration = Duration::from_millis(50);

/// How long, once the child has exited, its output is still awaited. A
/// command that hands its stdout or stderr to a process living on outside
/// it would otherwise hold the pipe open, and the slot, for as long as that
/// process lives. What arrived by then is kept and marked cut.
pub const OUTPUT_GRACE_AFTER_EXIT: Duration = Duration::from_secs(5);

/// How long a root approval keeps trying the cross-socket gate when it is
/// briefly held (a sweep, a cancel, a commit) before refusing.
pub const GATE_RETRY_WINDOW: Duration = Duration::from_secs(1);

/// The least time between two registered root requests. A request sooner
/// than this after the last one put on the phone is answered `busy`, so a
/// resident cannot cycle cards (and their tracing lines) as fast as it can
/// connect.
pub const ROOT_REGISTER_MIN_INTERVAL: Duration = Duration::from_secs(2);

/// How often the gate is tried again inside [`GATE_RETRY_WINDOW`].
const GATE_RETRY_TICK: Duration = Duration::from_millis(20);

/// The fixed refusal for a root approval while a deploy is being installed.
pub const DEPLOY_IN_PROGRESS: &str = "Not run: a deploy is being installed.";
/// The fixed refusal for a deploy approval while a root command runs.
pub const ROOT_COMMAND_RUNNING: &str = "Not installed: a root command is running.";

/// The refusal for a gate held by something other than an install.
pub const UPDATER_BUSY: &str = "Not run: the updater was busy.";
/// The refusal for an approved command whose run could not be started.
pub const COULD_NOT_START: &str = "Not run: the updater could not start it.";

const KEY_NOT_TRUSTED: &str = "Not run: this device's deploy key is not trusted.";
const NO_LONGER_WAITING: &str = "Not run: the request is no longer waiting.";
const UNREADABLE: &str = "Not run: the approval could not be read.";

// ------------------------------------------------------------------ running

/// What a run produced. `exit_code` is absent when the process ended on a
/// signal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunOutput {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub truncated: bool,
    pub timed_out: bool,
}

/// What runs an approved command, injected so no test starts a real unit.
pub trait RootRunner: Send + Sync {
    /// Runs `argv` as root in `cwd`, for at most `limit`. `Err` when the
    /// run could not be started at all, which is never reported as a run.
    fn run(&self, argv: &[String], cwd: &str, limit: Duration) -> anyhow::Result<RunOutput>;
    /// Whether the root command's unit may be running. `false` only when it
    /// has positively ended.
    fn active(&self) -> bool;
}

/// Runs one process and captures its output, injected under
/// [`SystemdRootRunner`] so its argv and its reading of `systemctl` can be
/// tested without either program.
pub trait CommandRunner: Send + Sync {
    /// Runs `argv` with stdin closed, capturing stdout and stderr up to
    /// [`ROOT_OUTPUT_CAP`] each, killing it after `limit`. `Err` when it
    /// could not be started.
    fn capture(&self, argv: &[String], limit: Duration) -> anyhow::Result<RunOutput>;
}

/// The real process runner.
pub struct ProcessRunner {
    /// See [`OUTPUT_GRACE_AFTER_EXIT`].
    pub output_grace: Duration,
}

impl Default for ProcessRunner {
    fn default() -> Self {
        Self {
            output_grace: OUTPUT_GRACE_AFTER_EXIT,
        }
    }
}

impl CommandRunner for ProcessRunner {
    fn capture(&self, argv: &[String], limit: Duration) -> anyhow::Result<RunOutput> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| anyhow::anyhow!("empty command"))?;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| anyhow::anyhow!("running {program}: {e}"))?;
        let stdout = child.stdout.take().map(capped_reader);
        let stderr = child.stderr.take().map(capped_reader);
        let started = Instant::now();
        let mut timed_out = false;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if started.elapsed() >= limit {
                timed_out = true;
                let _ = child.kill();
                break child.wait()?;
            }
            std::thread::sleep(CHILD_POLL);
        };
        let grace_ends = Instant::now() + self.output_grace;
        let (out, out_cut) = stdout.map(|r| r.collect(grace_ends)).unwrap_or_default();
        let (err, err_cut) = stderr.map(|r| r.collect(grace_ends)).unwrap_or_default();
        Ok(RunOutput {
            exit_code: status.code(),
            stdout: out,
            stderr: err,
            truncated: out_cut || err_cut,
            timed_out,
        })
    }
}

/// One pipe being read on a thread of its own: what has been kept so far,
/// and a signal when the pipe reached its end.
struct Captured {
    kept: Arc<Mutex<(Vec<u8>, bool)>>,
    done: mpsc::Receiver<()>,
}

impl Captured {
    /// What was read, waiting for the pipe's end until `grace_ends` at most.
    /// A pipe still open then is left to its thread, and what arrived so
    /// far is returned marked cut.
    fn collect(self, grace_ends: Instant) -> (Vec<u8>, bool) {
        let wait = grace_ends.saturating_duration_since(Instant::now());
        let ended = self.done.recv_timeout(wait).is_ok();
        let kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        (kept.0.clone(), kept.1 || !ended)
    }
}

/// Reads `source` to its end on a thread of its own, keeping the first
/// [`ROOT_OUTPUT_CAP`] bytes and dropping the rest.
fn capped_reader(mut source: impl std::io::Read + Send + 'static) -> Captured {
    let kept = Arc::new(Mutex::new((Vec::new(), false)));
    let (done_tx, done) = mpsc::channel();
    let shared = Arc::clone(&kept);
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match source.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut kept = shared.lock().unwrap_or_else(|e| e.into_inner());
                    let room = ROOT_OUTPUT_CAP.saturating_sub(kept.0.len());
                    if n > room {
                        kept.1 = true;
                    }
                    kept.0.extend_from_slice(&buf[..n.min(room)]);
                }
            }
        }
        let _ = done_tx.send(());
    });
    Captured { kept, done }
}

/// The real runner: one `systemd-run` per command, under the fixed unit
/// name.
pub struct SystemdRootRunner {
    commands: Arc<dyn CommandRunner>,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
}

impl SystemdRootRunner {
    /// Production's runner: real processes, output files in `store_dir`.
    pub fn in_store(store_dir: &Path) -> Self {
        Self::in_store_with(Arc::new(ProcessRunner::default()), store_dir)
    }

    /// A runner over `commands` whose unit writes [`ROOT_STDOUT_FILE`] and
    /// [`ROOT_STDERR_FILE`] in `store_dir`.
    pub fn in_store_with(commands: Arc<dyn CommandRunner>, store_dir: &Path) -> Self {
        Self::with_output_files(
            commands,
            store_dir.join(ROOT_STDOUT_FILE),
            store_dir.join(ROOT_STDERR_FILE),
        )
    }

    /// A runner over `commands` in the default store directory.
    pub fn with_commands(commands: Arc<dyn CommandRunner>) -> Self {
        Self::in_store_with(commands, Path::new(crate::store::DEFAULT_STORE_DIR))
    }

    /// A runner whose unit writes its output to these two files.
    pub fn with_output_files(
        commands: Arc<dyn CommandRunner>,
        stdout_path: impl Into<PathBuf>,
        stderr_path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            commands,
            stdout_path: stdout_path.into(),
            stderr_path: stderr_path.into(),
        }
    }
}

/// Creates `path` empty and owner-only before the unit opens it. The unit
/// opens it with `truncate:`, which keeps an existing file's mode, so a
/// command's output is never readable by another account whatever umask
/// the transient unit runs under.
fn prepare_output_file(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
}

/// Reads at most [`ROOT_OUTPUT_CAP`] bytes of `path`, and whether there was
/// more. A file that cannot be read reads as empty.
fn read_capped(path: &Path) -> (Vec<u8>, bool) {
    use std::io::Read as _;
    let Ok(file) = std::fs::File::open(path) else {
        return (Vec::new(), false);
    };
    let mut kept = Vec::new();
    let mut limited = file.take(ROOT_OUTPUT_CAP as u64 + 1);
    if limited.read_to_end(&mut kept).is_err() {
        return (Vec::new(), false);
    }
    let cut = kept.len() > ROOT_OUTPUT_CAP;
    kept.truncate(ROOT_OUTPUT_CAP);
    (kept, cut)
}

/// The exact command line a root command runs under. `argv` follows `--`
/// unchanged: `--expand-environment=no` keeps systemd from expanding `$X`
/// or `%h` in it, and no shell is involved unless `argv` names one. The
/// unit writes its own output to `stdout_path` and `stderr_path` and reads
/// nothing, so an updater restart during the run does not break what the
/// command prints; `--wait` is only for the exit status.
pub fn systemd_run_argv(
    argv: &[String],
    cwd: &str,
    limit: Duration,
    stdout_path: &Path,
    stderr_path: &Path,
) -> Vec<String> {
    let mut v: Vec<String> = [
        "systemd-run",
        "--unit=tunel-root-command",
        "--wait",
        "--collect",
        "--quiet",
        "--no-ask-password",
        "--expand-environment=no",
        "--service-type=exec",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    v.push(format!("--working-directory={cwd}"));
    v.push("-p".to_string());
    v.push(format!("RuntimeMaxSec={}", limit.as_secs()));
    v.push("-p".to_string());
    v.push("StandardInput=null".to_string());
    v.push("-p".to_string());
    v.push(format!("StandardOutput=truncate:{}", stdout_path.display()));
    v.push("-p".to_string());
    v.push(format!("StandardError=truncate:{}", stderr_path.display()));
    v.push("--setenv=HOME=/root".to_string());
    v.push("--".to_string());
    v.extend(argv.iter().cloned());
    v
}

/// The probe [`SystemdRootRunner::active`] runs. `--no-ask-password`, as on
/// [`systemd_run_argv`]: run by anyone but root it fails at once rather than
/// asking polkit for a desktop password dialog.
pub fn active_probe_argv() -> Vec<String> {
    [
        "systemctl",
        "--no-ask-password",
        "show",
        "tunel-root-command.service",
        "-p",
        "ActiveState",
        "--value",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Reads the probe's answer. Only `inactive` or `failed` from a probe that
/// exited cleanly means the unit has ended (a collected unit reads
/// `inactive`). Every other state, and any failure to ask, counts as active,
/// so an uncertain answer refuses rather than admits.
pub fn read_active_state(answer: &anyhow::Result<RunOutput>) -> bool {
    let Ok(out) = answer else { return true };
    if out.exit_code != Some(0) || out.timed_out {
        return true;
    }
    let Ok(text) = std::str::from_utf8(&out.stdout) else {
        return true;
    };
    !matches!(text.trim(), "inactive" | "failed")
}

impl RootRunner for SystemdRootRunner {
    fn run(&self, argv: &[String], cwd: &str, limit: Duration) -> anyhow::Result<RunOutput> {
        prepare_output_file(&self.stdout_path)
            .map_err(|e| anyhow::anyhow!("preparing {}: {e}", self.stdout_path.display()))?;
        prepare_output_file(&self.stderr_path)
            .map_err(|e| anyhow::anyhow!("preparing {}: {e}", self.stderr_path.display()))?;
        let command = systemd_run_argv(argv, cwd, limit, &self.stdout_path, &self.stderr_path);
        let started = Instant::now();
        let client = self
            .commands
            .capture(&command, limit + CLIENT_MARGIN)
            .map_err(|e| anyhow::anyhow!("could not start systemd-run: {e}"))?;
        let (stdout, out_cut) = read_capped(&self.stdout_path);
        let (mut stderr, mut err_cut) = read_capped(&self.stderr_path);
        // With `--quiet` the client prints only its own failures (a unit
        // that could not be started, say). They follow the command's own
        // error output, inside the same cap.
        let room = ROOT_OUTPUT_CAP.saturating_sub(stderr.len());
        err_cut |= client.stderr.len() > room;
        stderr.extend_from_slice(&client.stderr[..client.stderr.len().min(room)]);
        Ok(RunOutput {
            exit_code: client.exit_code,
            stdout,
            stderr,
            truncated: out_cut || err_cut,
            // `RuntimeMaxSec` stops the unit at `limit`; the client then
            // returns, so a run that lasted that long was stopped.
            timed_out: client.timed_out || started.elapsed() >= limit,
        })
    }

    fn active(&self) -> bool {
        read_active_state(
            &self
                .commands
                .capture(&active_probe_argv(), ACTIVE_PROBE_LIMIT),
        )
    }
}

// ------------------------------------------------------------------ session

/// Which resident a connection on `stage.sock` comes from, if any.
pub trait PeerSession: Send + Sync {
    fn model_id(&self, stream: &UnixStream) -> Option<String>;
}

/// The slot's settings. [`Default`] gives production's.
#[derive(Clone)]
pub struct RootConfig {
    /// How long a card waits for an answer, in milliseconds.
    pub expiry_ms: u64,
    /// The wall-clock ceiling handed to the runner.
    pub command_limit: Duration,
    /// Who is asking: production reads the caller's cgroup.
    pub session: Arc<dyn PeerSession>,
    /// Starts the thread an approved command runs on. Injected so a test can
    /// make it fail.
    pub spawner: Spawner,
    /// See [`GATE_RETRY_WINDOW`].
    pub gate_retry: Duration,
    /// See [`ROOT_REGISTER_MIN_INTERVAL`].
    pub register_min_interval: Duration,
}

/// Starts `job` on a thread of its own.
pub type Spawner = fn(Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()>;

/// Production's [`Spawner`].
pub fn spawn_root_thread(job: Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("root-command".to_string())
        .spawn(job)
        .map(|_| ())
}

impl Default for RootConfig {
    fn default() -> Self {
        Self {
            expiry_ms: crate::stage::STAGE_EXPIRY_MS,
            command_limit: ROOT_COMMAND_LIMIT,
            session: Arc::new(crate::stage::CgroupPeerSession),
            spawner: spawn_root_thread,
            gate_retry: GATE_RETRY_WINDOW,
            register_min_interval: ROOT_REGISTER_MIN_INTERVAL,
        }
    }
}

// --------------------------------------------------------------------- slot

/// The updater's own record of a pending request: what the phone was shown
/// and what an approval is checked against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRoot {
    pub request_id: String,
    pub argv: Vec<String>,
    pub cwd: String,
    pub model_id: Option<String>,
    pub requested_at: u64,
    pub expires_at: u64,
}

impl PendingRoot {
    pub fn card(&self) -> RootCard {
        RootCard {
            request_id: self.request_id.clone(),
            model_id: self.model_id.clone(),
            argv: self.argv.clone(),
            cwd: self.cwd.clone(),
            requested_at: self.requested_at,
            expires_at: self.expires_at,
        }
    }
}

/// What the held caller is told.
#[derive(Debug)]
pub enum RootAnswer {
    Ran(RunOutput),
    /// Approved, but not run; the sentence says why.
    Refused(String),
    Declined,
    Expired,
    Withdrawn,
}

/// Why a request was not registered.
#[derive(Debug, PartialEq, Eq)]
pub enum RegisterError {
    /// A request is on the phone, a command is running, or the unit may be.
    Busy,
    /// Asked sooner than [`ROOT_REGISTER_MIN_INTERVAL`] after the last
    /// request was put on the phone.
    TooSoon,
}

/// A registered request, for the caller's connection to wait on.
pub struct Registration {
    pub request_id: String,
    /// When the card expires, on the monotonic clock.
    pub deadline: Instant,
    pub answers: mpsc::Receiver<RootAnswer>,
}

enum SlotState {
    Empty,
    Pending {
        record: PendingRoot,
        deadline: Instant,
        caller: UnixStream,
        answer: mpsc::Sender<RootAnswer>,
    },
    Running {
        /// `None` for a unit found active when this updater started.
        id: Option<String>,
        answer: Option<mpsc::Sender<RootAnswer>>,
    },
}

struct Inner {
    state: SlotState,
    used: HashSet<String>,
    /// When the last request was put on the phone; see
    /// [`ROOT_REGISTER_MIN_INTERVAL`].
    last_registered: Option<Instant>,
}

/// The one root request this updater holds. See the module doc.
pub struct RootSlot {
    store: Arc<Store>,
    runner: Arc<dyn RootRunner>,
    config: RootConfig,
    inner: Mutex<Inner>,
    events: broadcast::Sender<UpdaterToTun>,
    /// How many deploy approvals are being handled right now under the
    /// cross-socket gate, so a root approval that finds the gate held can
    /// tell an install from a brief hold by something else.
    installing: AtomicUsize,
}

/// Marks a deploy approval in progress for as long as it lives. See
/// [`RootSlot::installing`].
pub struct InstallMark<'a>(&'a AtomicUsize);

impl Drop for InstallMark<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl RootSlot {
    /// A slot over `store`. If the unit is active now (an updater restarted
    /// while a command ran), the slot starts as running, with no card, until
    /// a sweep sees the unit gone.
    pub fn new(store: Arc<Store>, runner: Arc<dyn RootRunner>, config: RootConfig) -> Self {
        let state = if runner.active() {
            tracing::warn!(
                "root: {ROOT_COMMAND_UNIT}.service is active at startup; holding the slot"
            );
            SlotState::Running {
                id: None,
                answer: None,
            }
        } else {
            SlotState::Empty
        };
        let (events, _) = broadcast::channel(64);
        Self {
            store,
            runner,
            config,
            inner: Mutex::new(Inner {
                state,
                used: HashSet::new(),
                last_registered: None,
            }),
            events,
            installing: AtomicUsize::new(0),
        }
    }

    /// Held by `card.sock` while a deploy approval runs under the
    /// cross-socket gate.
    pub fn installing(&self) -> InstallMark<'_> {
        self.installing.fetch_add(1, Ordering::SeqCst);
        InstallMark(&self.installing)
    }

    /// Whether a deploy is being installed or checked right now.
    fn deploy_in_progress(&self) -> bool {
        self.installing.load(Ordering::SeqCst) > 0 || self.store.watchdog_state_exists()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn config(&self) -> &RootConfig {
        &self.config
    }

    /// Every root card and result this slot publishes from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<UpdaterToTun> {
        self.events.subscribe()
    }

    /// Sends `frame` to every `card.sock` connection, beside the root
    /// frames. `stage.sock` uses it to tell the phones a staged build is gone.
    pub fn broadcast_frame(&self, frame: UpdaterToTun) {
        let _ = self.events.send(frame);
    }

    /// The card a new `card.sock` connection is sent, while one is pending.
    pub fn pending_card(&self) -> Option<RootCard> {
        match &self.lock().state {
            SlotState::Pending { record, .. } => Some(record.card()),
            _ => None,
        }
    }

    /// The `running` result a new `card.sock` connection is sent while an
    /// approved command runs, so a phone that reloads (or a `tunneld` that
    /// restarted) reads the command as running rather than as a card it can
    /// approve again. `None` when nothing runs, and for a unit found active
    /// at startup, which has no request to name.
    pub fn running_result(&self) -> Option<RootResult> {
        match &self.lock().state {
            SlotState::Running { id: Some(id), .. } => Some(running_result(id)),
            _ => None,
        }
    }

    /// Whether a deploy must not install now: a command holds the slot, or
    /// the unit may be running.
    pub fn blocks_install(&self) -> bool {
        if matches!(self.lock().state, SlotState::Running { .. }) {
            return true;
        }
        self.runner.active()
    }

    /// Puts `record` on the phone, holding `caller` to watch for a hang-up.
    pub fn register(
        &self,
        record: PendingRoot,
        caller: UnixStream,
    ) -> Result<Registration, RegisterError> {
        // The slot and the interval are checked before the unit is probed,
        // so a resident asking in a loop never makes this daemon spawn
        // `systemctl` faster than the interval allows.
        self.admissible(&self.lock())?;
        if self.runner.active() {
            return Err(RegisterError::Busy);
        }
        let deadline = Instant::now() + Duration::from_millis(self.config.expiry_ms);
        let (answer, answers) = mpsc::channel();
        let mut inner = self.lock();
        self.admissible(&inner)?;
        inner.last_registered = Some(Instant::now());
        let card = record.card();
        let request_id = record.request_id.clone();
        // A request decides nothing, so it goes to tracing and never to
        // log.jsonl: a resident can ask as often as the interval allows, and
        // the log records only what the phone decided and what ran.
        tracing::info!(
            request_id = %request_id,
            argv = ?record.argv,
            cwd = %record.cwd,
            model_id = ?record.model_id,
            "root: a request is on the phone"
        );
        inner.state = SlotState::Pending {
            record,
            deadline,
            caller,
            answer,
        };
        let _ = self.events.send(UpdaterToTun::RootCard(card));
        Ok(Registration {
            request_id,
            deadline,
            answers,
        })
    }

    /// Whether a request may be put on the phone now, before the unit is
    /// asked about.
    fn admissible(&self, inner: &Inner) -> Result<(), RegisterError> {
        if !matches!(inner.state, SlotState::Empty) {
            return Err(RegisterError::Busy);
        }
        if inner.last_registered.is_some_and(|last| {
            Instant::now().duration_since(last) < self.config.register_min_interval
        }) {
            return Err(RegisterError::TooSoon);
        }
        Ok(())
    }

    /// The caller hung up: withdraws the card if `id` is still pending.
    pub fn withdraw(&self, id: &str) -> bool {
        self.end_pending(id, RootOutcome::Withdrawn)
    }

    /// The card's time is up: expires it if `id` is still pending.
    pub fn expire(&self, id: &str) -> bool {
        self.end_pending(id, RootOutcome::Expired)
    }

    /// Moves a pending `id` to empty with `outcome` (withdrawn, expired or
    /// declined), publishing it and telling the caller.
    fn end_pending(&self, id: &str, outcome: RootOutcome) -> bool {
        let mut inner = self.lock();
        let SlotState::Pending { record, .. } = &inner.state else {
            return false;
        };
        if record.request_id != id {
            return false;
        }
        let SlotState::Pending { answer, record, .. } =
            std::mem::replace(&mut inner.state, SlotState::Empty)
        else {
            unreachable!("matched as pending above");
        };
        // Published before the lock is released, so a card registered next
        // can never reach a connection ahead of this result.
        // log.jsonl records only what follows an operator's action on the
        // phone. A withdrawal or an expiry follows none, so it goes to
        // tracing: otherwise a resident could grow the log with requests
        // nobody ever answers.
        let reply = match outcome {
            RootOutcome::Withdrawn => {
                tracing::info!(request_id = %id, "root: the caller stopped waiting");
                RootAnswer::Withdrawn
            }
            RootOutcome::Expired => {
                tracing::info!(request_id = %id, "root: the card expired unanswered");
                RootAnswer::Expired
            }
            _ => {
                self.log(
                    LogEvent::RootDeclined,
                    id,
                    json!({"argv": record.argv, "cwd": record.cwd}),
                );
                RootAnswer::Declined
            }
        };
        self.publish(id, outcome, None, String::new());
        drop(inner);
        let _ = answer.send(reply);
        true
    }

    /// The periodic sweep: frees a slot held for a unit found at startup
    /// once that unit has ended.
    pub fn sweep(&self) {
        let startup_hold = matches!(self.lock().state, SlotState::Running { id: None, .. });
        if !startup_hold || self.runner.active() {
            return;
        }
        let mut inner = self.lock();
        if matches!(inner.state, SlotState::Running { id: None, .. }) {
            inner.state = SlotState::Empty;
            tracing::info!("root: the unit found at startup has ended; the slot is free");
        }
    }

    /// The phone's answer to a root card. Declines and approvals of a pending
    /// request are published to every connection; anything refused is
    /// returned for the asking connection alone. An approval that verifies
    /// is handed to a thread of its own, so the card reader never waits on a
    /// command.
    pub fn respond(self: &Arc<Self>, payload: &Value, gate: &Mutex<()>) -> Option<RootResult> {
        let claimed_id = payload
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let response = match serde_json::from_value::<SignedAction>(payload.clone()) {
            Ok(SignedAction::RootResponse(response)) => response,
            _ => return self.end_refused(&claimed_id, UNREADABLE, "unreadable"),
        };
        let id = response.request_id.clone();
        if response.decision == RootDecision::Decline {
            if self.end_pending(&id, RootOutcome::Declined) {
                return None;
            }
            return Some(self.refuse(&id, NO_LONGER_WAITING, "not pending"));
        }

        let Some(record) = self.pending_record(&id) else {
            return Some(self.refuse(&id, NO_LONGER_WAITING, "not pending"));
        };
        if let Err(err) = verify_root(&self.store, &record, payload) {
            let message = match err {
                VerifyError::BadSignature | VerifyError::NoPinnedSigner => KEY_NOT_TRUSTED,
                VerifyError::NoSuchRequest => NO_LONGER_WAITING,
                _ => UNREADABLE,
            };
            return self.end_refused(&id, message, &err.to_string());
        }

        // Held for the transition alone, never across the run. A brief hold
        // by a sweep, a cancel or a commit is waited out for a moment; an
        // install is not.
        let tried_until = Instant::now() + self.config.gate_retry;
        let _gate = loop {
            match gate.try_lock() {
                Ok(guard) => break guard,
                Err(TryLockError::Poisoned(p)) => break p.into_inner(),
                Err(TryLockError::WouldBlock) => {
                    if self.deploy_in_progress() {
                        return self.end_refused(
                            &id,
                            DEPLOY_IN_PROGRESS,
                            "a deploy holds the gate",
                        );
                    }
                    if Instant::now() >= tried_until {
                        return self.end_refused(&id, UPDATER_BUSY, "the gate stayed busy");
                    }
                    std::thread::sleep(GATE_RETRY_TICK);
                }
            }
        };
        // Read under the gate: every write of `watchdog.json` happens under
        // it, so this answer cannot go stale before the transition.
        if self.store.watchdog_state_exists() {
            drop(_gate);
            return self.end_refused(&id, DEPLOY_IN_PROGRESS, "watchdog.json exists");
        }
        match self.take_running(&id, payload) {
            Taken::Running(record) => {
                drop(_gate);
                let slot = Arc::clone(self);
                let id_for_failure = record.request_id.clone();
                let spawned = (self.config.spawner)(Box::new(move || slot.run_and_finish(&record)));
                if let Err(err) = spawned {
                    // Never run inline: this is the card reader's thread, and
                    // a command there would leave every later frame, a
                    // deploy's commit included, unread for its whole run.
                    // The id stays used, so it can never run later.
                    tracing::error!(error = %err, "root: could not start the run thread; not run");
                    self.fail_start(&id_for_failure, &err.to_string());
                }
                None
            }
            Taken::Expired => {
                drop(_gate);
                self.expire(&id);
                None
            }
            Taken::Gone => {
                drop(_gate);
                self.withdraw(&id);
                None
            }
            Taken::Unverified(err) => {
                drop(_gate);
                self.end_refused(&id, KEY_NOT_TRUSTED, &err.to_string())
            }
            Taken::NotPending => Some(self.refuse(&id, NO_LONGER_WAITING, "not pending")),
        }
    }

    /// Refuses an answer to `id`. When `id` is the pending request, the
    /// refusal ends it: the slot is freed, the id can never run, the
    /// refusal is published to every connection and the waiting resident
    /// is told the same sentence. Otherwise the refusal is returned for the
    /// asking connection alone.
    fn end_refused(&self, id: &str, message: &str, why: &str) -> Option<RootResult> {
        let mut inner = self.lock();
        let pending = matches!(
            &inner.state,
            SlotState::Pending { record, .. } if record.request_id == id
        );
        if !pending {
            drop(inner);
            return Some(self.refuse(id, message, why));
        }
        let SlotState::Pending { answer, .. } =
            std::mem::replace(&mut inner.state, SlotState::Empty)
        else {
            unreachable!("matched as pending above");
        };
        inner.used.insert(id.to_string());
        tracing::warn!(request_id = %id, reason = %why, "root: approval refused; the request ends");
        self.log(LogEvent::RootRefused, id, json!({"reason": why}));
        // Published before the lock is released, like every other ending.
        self.publish(id, RootOutcome::Refused, None, message.to_string());
        drop(inner);
        let _ = answer.send(RootAnswer::Refused(message.to_string()));
        None
    }

    /// An approved command whose thread could not be started: frees the
    /// slot, keeps the id used, publishes a refusal and tells the caller.
    fn fail_start(&self, id: &str, why: &str) {
        let mut inner = self.lock();
        let answer = match std::mem::replace(&mut inner.state, SlotState::Empty) {
            SlotState::Running {
                id: Some(running),
                answer,
            } if running == id => answer,
            other => {
                inner.state = other;
                None
            }
        };
        self.log(
            LogEvent::RootRefused,
            id,
            json!({"reason": format!("could not start: {why}")}),
        );
        self.publish(id, RootOutcome::Refused, None, COULD_NOT_START.to_string());
        drop(inner);
        if let Some(answer) = answer {
            let _ = answer.send(RootAnswer::Refused(COULD_NOT_START.to_string()));
        }
    }

    fn run_and_finish(&self, record: &PendingRoot) {
        match self
            .runner
            .run(&record.argv, &record.cwd, self.config.command_limit)
        {
            Ok(out) => self.finish(record, out),
            Err(err) => {
                // Nothing ran, so this is never reported as a run.
                tracing::error!(error = %err, request_id = %record.request_id, "root: the run could not start");
                self.fail_start(&record.request_id, &err.to_string());
            }
        }
    }

    fn pending_record(&self, id: &str) -> Option<PendingRoot> {
        let inner = self.lock();
        if inner.used.contains(id) {
            return None;
        }
        match &inner.state {
            SlotState::Pending { record, .. } if record.request_id == id => Some(record.clone()),
            _ => None,
        }
    }

    /// The atomic half of an approval: under the slot lock, `id` must still
    /// be pending, unused, unexpired and its caller connected.
    fn take_running(&self, id: &str, payload: &Value) -> Taken {
        let mut inner = self.lock();
        let SlotState::Pending {
            record,
            deadline,
            caller,
            ..
        } = &inner.state
        else {
            return Taken::NotPending;
        };
        if record.request_id != id || inner.used.contains(id) {
            return Taken::NotPending;
        }
        if Instant::now() >= *deadline {
            return Taken::Expired;
        }
        if hung_up(caller) {
            return Taken::Gone;
        }
        // Checked again here, against the pinned keys as they are now: an
        // `untrust` that finished after the first check refuses the run.
        if let Err(err) = verify_root(&self.store, record, payload) {
            return Taken::Unverified(err);
        }
        let SlotState::Pending { record, answer, .. } = std::mem::replace(
            &mut inner.state,
            SlotState::Running {
                id: Some(id.to_string()),
                answer: None,
            },
        ) else {
            unreachable!("matched as pending above");
        };
        inner.state = SlotState::Running {
            id: Some(id.to_string()),
            answer: Some(answer),
        };
        inner.used.insert(id.to_string());
        // Published under the lock and before the run is handed to its
        // thread: from here until the final result, every phone reads the
        // command as running, never as a card it could approve again.
        let _ = self
            .events
            .send(UpdaterToTun::RootResult(running_result(id)));
        Taken::Running(record)
    }

    /// The run ended: frees the slot, records and publishes the outcome, and
    /// answers the caller if it is still there.
    fn finish(&self, record: &PendingRoot, out: RunOutput) {
        let mut inner = self.lock();
        let answer = match std::mem::replace(&mut inner.state, SlotState::Empty) {
            SlotState::Running {
                id: Some(id),
                answer,
            } if id == record.request_id => answer,
            other => {
                inner.state = other;
                tracing::error!(request_id = %record.request_id, "root: a run ended for a request the slot does not hold");
                None
            }
        };
        self.log(
            LogEvent::RootRan,
            &record.request_id,
            json!({
                "argv": record.argv,
                "cwd": record.cwd,
                "exit_code": out.exit_code,
                "timed_out": out.timed_out,
                "truncated": out.truncated,
            }),
        );
        self.publish(
            &record.request_id,
            RootOutcome::Ran,
            out.exit_code,
            String::new(),
        );
        drop(inner);
        if let Some(answer) = answer {
            let _ = answer.send(RootAnswer::Ran(out));
        }
    }

    fn refuse(&self, id: &str, message: &str, why: &str) -> RootResult {
        tracing::warn!(request_id = %id, reason = %why, "root: approval refused");
        self.log(LogEvent::RootRefused, id, json!({"reason": why}));
        RootResult {
            request_id: id.to_string(),
            outcome: RootOutcome::Refused,
            exit_code: None,
            message: message.to_string(),
        }
    }

    fn publish(&self, id: &str, outcome: RootOutcome, exit_code: Option<i32>, message: String) {
        let _ = self.events.send(UpdaterToTun::RootResult(RootResult {
            request_id: id.to_string(),
            outcome,
            exit_code,
            message,
        }));
    }

    fn log(&self, event: LogEvent, id: &str, detail: Value) {
        if let Err(err) = self.store.append_log(LogEntry {
            ts: proto::frame::now_ms(),
            event,
            request_id: id.to_string(),
            sha256: String::new(),
            serial: None,
            sig: None,
            detail: Some(detail.to_string()),
        }) {
            tracing::error!(error = %err, request_id = %id, "root: could not record {event:?}");
        }
    }
}

/// The result that says an approved command has started and not ended.
fn running_result(id: &str) -> RootResult {
    RootResult {
        request_id: id.to_string(),
        outcome: RootOutcome::Running,
        exit_code: None,
        message: String::new(),
    }
}

enum Taken {
    Unverified(VerifyError),
    Running(PendingRoot),
    Expired,
    Gone,
    NotPending,
}

/// Whether the caller on `stream` has hung up or shut its write side. Data
/// waiting to be read is not a hang-up, and neither is silence.
pub fn hung_up(stream: &UnixStream) -> bool {
    let mut fd = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLRDHUP,
        revents: 0,
    };
    let rc = loop {
        // SAFETY: `fd` is one valid pollfd for a descriptor `stream` owns
        // for the length of the call.
        let rc = unsafe { libc::poll(&mut fd, 1, 0) };
        if rc < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        break rc;
    };
    if rc < 0 {
        return false;
    }
    fd.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

// ------------------------------------------------------------------- verify

/// Checks a root approval's inner signature against a pinned deploy key,
/// over [`root_inner_string`] built from `pending`, the updater's own
/// record. Nothing but `request_id`, `decision` and `root_sig` is read from
/// `payload`.
pub fn verify_root(
    store: &Store,
    pending: &PendingRoot,
    payload: &Value,
) -> Result<(), VerifyError> {
    let response = match serde_json::from_value::<SignedAction>(payload.clone()) {
        Ok(SignedAction::RootResponse(response)) => response,
        Ok(_) => return Err(VerifyError::WrongAction),
        Err(_) => return Err(VerifyError::Malformed { field: "action" }),
    };
    if response.request_id != pending.request_id {
        return Err(VerifyError::NoSuchRequest);
    }
    if response.decision != RootDecision::Approve {
        return Err(VerifyError::Malformed { field: "decision" });
    }
    let pinned = store.pinned_signers();
    if pinned.is_empty() {
        return Err(VerifyError::NoPinnedSigner);
    }
    let sig = response
        .root_sig
        .as_deref()
        .ok_or(VerifyError::Malformed { field: "root_sig" })?;
    let signature = verify::decode_signature(sig)?;
    let message = root_inner_string(&pending.request_id, &pending.argv, &pending.cwd);
    if !verify::any_signer_verifies(&pinned, &message, &signature) {
        return Err(VerifyError::BadSignature);
    }
    Ok(())
}

// -------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct Recording {
        argv: Mutex<Vec<Vec<String>>>,
        answer: Mutex<Option<anyhow::Result<RunOutput>>>,
    }

    impl Recording {
        fn answering(answer: anyhow::Result<RunOutput>) -> Arc<Self> {
            Arc::new(Self {
                argv: Mutex::default(),
                answer: Mutex::new(Some(answer)),
            })
        }
    }

    impl CommandRunner for Recording {
        fn capture(&self, argv: &[String], _limit: Duration) -> anyhow::Result<RunOutput> {
            self.argv.lock().unwrap().push(argv.to_vec());
            self.answer
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| Ok(RunOutput::default()))
        }
    }

    fn said(text: &str) -> anyhow::Result<RunOutput> {
        Ok(RunOutput {
            exit_code: Some(0),
            stdout: text.as_bytes().to_vec(),
            ..RunOutput::default()
        })
    }

    /// Rule: the argument list reaches `systemd-run` after `--`, element for
    /// element and byte for byte, with variable expansion turned off; the
    /// unit reads nothing and writes its own output to the two fixed files;
    /// the whole command line is pinned.
    ///
    /// Mutation: drop `--expand-environment=no`, or join `argv` into one
    /// string, or put `--pipe` back. Run: the vector differs and the
    /// assertion fails.
    #[test]
    fn argv_reaches_systemd_run_unexpanded() {
        let dir = tempfile::tempdir().unwrap();
        let commands = Recording::answering(said(""));
        let runner = SystemdRootRunner::with_output_files(
            commands.clone(),
            dir.path().join("root-stdout"),
            dir.path().join("root-stderr"),
        );
        let argv: Vec<String> = ["sh", "-c", "echo $HOME ${X} %h"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        runner
            .run(&argv, "/srv/a dir", Duration::from_secs(1800))
            .unwrap();
        let out = format!(
            "StandardOutput=truncate:{}",
            dir.path().join("root-stdout").display()
        );
        let err = format!(
            "StandardError=truncate:{}",
            dir.path().join("root-stderr").display()
        );
        let expected: Vec<String> = [
            "systemd-run",
            "--unit=tunel-root-command",
            "--wait",
            "--collect",
            "--quiet",
            "--no-ask-password",
            "--expand-environment=no",
            "--service-type=exec",
            "--working-directory=/srv/a dir",
            "-p",
            "RuntimeMaxSec=1800",
            "-p",
            "StandardInput=null",
            "-p",
            &out,
            "-p",
            &err,
            "--setenv=HOME=/root",
            "--",
            "sh",
            "-c",
            "echo $HOME ${X} %h",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(commands.argv.lock().unwrap().clone(), vec![expected]);
    }

    /// Rule: the output files are derived from the updater's store
    /// directory, and the default store resolves them to
    /// `/var/lib/tunel-updated/root-stdout` and `root-stderr`.
    ///
    /// Mutation: ignore `store_dir` in `in_store_with` and use the default
    /// store. Run: the redirections name the default directory and the first
    /// assertion fails.
    #[test]
    fn the_output_files_live_in_the_store_directory() {
        let dir = tempfile::tempdir().unwrap();
        let commands = Recording::answering(said(""));
        let runner = SystemdRootRunner::in_store_with(commands.clone(), dir.path());
        runner
            .run(&["id".to_string()], "/", Duration::from_secs(60))
            .unwrap();
        let argv = commands.argv.lock().unwrap()[0].clone();
        let stdout = format!(
            "StandardOutput=truncate:{}",
            dir.path().join("root-stdout").display()
        );
        let stderr = format!(
            "StandardError=truncate:{}",
            dir.path().join("root-stderr").display()
        );
        assert!(argv.contains(&stdout), "{argv:?}");
        assert!(argv.contains(&stderr), "{argv:?}");
        let default = Path::new(crate::store::DEFAULT_STORE_DIR);
        assert_eq!(
            [
                default.join(ROOT_STDOUT_FILE),
                default.join(ROOT_STDERR_FILE)
            ],
            [
                PathBuf::from("/var/lib/tunel-updated/root-stdout"),
                PathBuf::from("/var/lib/tunel-updated/root-stderr")
            ]
        );
    }

    /// Stands in for `systemd-run`: writes what the unit would have written
    /// to its two files, and prints nothing itself.
    struct UnitWrites {
        stdout: PathBuf,
        stderr: PathBuf,
        out: Vec<u8>,
        err: Vec<u8>,
        modes: Mutex<Vec<u32>>,
    }

    impl CommandRunner for UnitWrites {
        fn capture(&self, _argv: &[String], _limit: Duration) -> anyhow::Result<RunOutput> {
            use std::os::unix::fs::PermissionsExt as _;
            for path in [&self.stdout, &self.stderr] {
                let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
                self.modes.lock().unwrap().push(mode);
            }
            // `truncate:` keeps the file's mode and empties it.
            std::fs::write(&self.stdout, &self.out)?;
            std::fs::write(&self.stderr, &self.err)?;
            Ok(RunOutput {
                exit_code: Some(4),
                ..RunOutput::default()
            })
        }
    }

    /// Rule: what the command printed is read from the unit's own files, not
    /// from the `systemd-run` client, capped at `ROOT_OUTPUT_CAP` and marked
    /// when cut. The files are made owner-only and empty before the run,
    /// whatever a previous run left in them.
    ///
    /// Mutation: return the client's (empty) output instead of reading the
    /// files. Run: `stdout` is empty and the assertion fails. Second
    /// mutation: skip `prepare_output_file`. Run: the modes seen by the unit
    /// are not 0600 (the stale file was 0644) and the assertion fails.
    #[test]
    fn output_is_read_from_the_units_own_files() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let stdout = dir.path().join("root-stdout");
        let stderr = dir.path().join("root-stderr");
        std::fs::write(&stdout, b"stale from an earlier run").unwrap();
        std::fs::set_permissions(&stdout, std::fs::Permissions::from_mode(0o644)).unwrap();
        let commands = Arc::new(UnitWrites {
            stdout: stdout.clone(),
            stderr: stderr.clone(),
            out: vec![b'o'; ROOT_OUTPUT_CAP + 10],
            err: b"warn\n".to_vec(),
            modes: Mutex::default(),
        });
        let runner = SystemdRootRunner::with_output_files(commands.clone(), &stdout, &stderr);
        let out = runner
            .run(&["id".to_string()], "/", Duration::from_secs(60))
            .unwrap();
        assert_eq!(out.exit_code, Some(4));
        assert_eq!(out.stdout.len(), ROOT_OUTPUT_CAP);
        assert_eq!(out.stderr, b"warn\n");
        assert!(out.truncated);
        assert_eq!(*commands.modes.lock().unwrap(), vec![0o600, 0o600]);
    }

    /// Rule: a `systemd-run` that cannot be started is an error, never a run.
    ///
    /// Mutation: map the client's spawn error to a `RunOutput`. Run: `run`
    /// returns `Ok` and the assertion fails.
    #[test]
    fn a_client_that_cannot_start_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let commands = Recording::answering(Err(anyhow::anyhow!("no systemd-run")));
        let runner = SystemdRootRunner::with_output_files(
            commands,
            dir.path().join("o"),
            dir.path().join("e"),
        );
        assert!(runner
            .run(&["id".to_string()], "/", Duration::from_secs(60))
            .is_err());
    }

    /// Rule: `active()` asks `systemctl show … ActiveState` and is `false`
    /// only for a clean `inactive` or `failed`. Every other state, and every
    /// failure to ask, reads as active.
    ///
    /// Mutation: return `false` for anything but `active`. Run: the
    /// `activating`, `deactivating`, `reloading`, unknown, empty, non-zero
    /// exit, timeout and spawn-failure cases fail. Dropping
    /// `--no-ask-password` from `active_probe_argv` fails the exact-vector
    /// assertion at the end.
    #[test]
    fn active_is_false_only_for_a_positive_end() {
        let cases: Vec<(anyhow::Result<RunOutput>, bool)> = vec![
            (said("inactive\n"), false),
            (said("failed\n"), false),
            (said("active\n"), true),
            (said("activating\n"), true),
            (said("deactivating\n"), true),
            (said("reloading\n"), true),
            (said("maintenance\n"), true),
            (said(""), true),
            (
                Ok(RunOutput {
                    exit_code: Some(1),
                    stdout: b"inactive\n".to_vec(),
                    ..RunOutput::default()
                }),
                true,
            ),
            (
                Ok(RunOutput {
                    exit_code: Some(0),
                    stdout: b"inactive\n".to_vec(),
                    timed_out: true,
                    ..RunOutput::default()
                }),
                true,
            ),
            (
                Ok(RunOutput {
                    exit_code: Some(0),
                    stdout: vec![0xff, 0xfe],
                    ..RunOutput::default()
                }),
                true,
            ),
            (Err(anyhow::anyhow!("no systemctl")), true),
        ];
        for (answer, expected) in cases {
            let shown = format!("{answer:?}");
            let commands = Recording::answering(answer);
            let runner = SystemdRootRunner::with_commands(commands.clone());
            assert_eq!(runner.active(), expected, "{shown}");
            assert_eq!(
                commands.argv.lock().unwrap().clone(),
                vec![active_probe_argv()]
            );
        }
        assert_eq!(
            active_probe_argv(),
            vec![
                "systemctl",
                "--no-ask-password",
                "show",
                "tunel-root-command.service",
                "-p",
                "ActiveState",
                "--value"
            ]
        );
    }

    /// Rule: output past `ROOT_OUTPUT_CAP` is read and dropped, and marked.
    ///
    /// Mutation: stop reading at the cap. Run: the child blocks on a full
    /// pipe and the run reports a timeout instead of exit 0.
    #[test]
    fn output_past_the_cap_is_drained_and_marked() {
        let argv: Vec<String> = [
            "sh",
            "-c",
            "head -c 300000 /dev/zero && head -c 10 /dev/zero >&2",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let out = ProcessRunner::default()
            .capture(&argv, Duration::from_secs(10))
            .unwrap();
        assert_eq!(out.exit_code, Some(0));
        assert!(!out.timed_out);
        assert!(out.truncated);
        assert_eq!(out.stdout.len(), ROOT_OUTPUT_CAP);
        assert_eq!(out.stderr.len(), 10);
    }

    struct Fake {
        runs: AtomicUsize,
        active: AtomicBool,
    }

    impl RootRunner for Fake {
        fn run(&self, _argv: &[String], _cwd: &str, _limit: Duration) -> anyhow::Result<RunOutput> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            Ok(RunOutput::default())
        }
        fn active(&self) -> bool {
            self.active.load(Ordering::SeqCst)
        }
    }

    struct Nobody;
    impl PeerSession for Nobody {
        fn model_id(&self, _stream: &UnixStream) -> Option<String> {
            None
        }
    }

    fn record(id: &str) -> PendingRoot {
        PendingRoot {
            request_id: id.to_string(),
            argv: vec!["id".to_string()],
            cwd: "/".to_string(),
            model_id: None,
            requested_at: 0,
            expires_at: 0,
        }
    }

    /// Rule: a caller that disconnects between an approval's verification
    /// and its transition is not run: the transition itself checks the
    /// caller, under the slot lock, and withdraws instead.
    ///
    /// Mutation: drop the `hung_up(caller)` check in `take_running`. Run:
    /// the slot moves to running and the assertion on `Taken::Gone` fails.
    #[test]
    fn a_disconnect_between_verification_and_the_transition_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).unwrap());
        let fake = Arc::new(Fake {
            runs: AtomicUsize::new(0),
            active: AtomicBool::new(false),
        });
        let slot = RootSlot::new(
            store,
            fake.clone(),
            RootConfig {
                session: Arc::new(Nobody),
                register_min_interval: Duration::ZERO,
                ..RootConfig::default()
            },
        );
        let (ours, theirs) = UnixStream::pair().unwrap();
        slot.register(record("r1"), ours).unwrap();
        // Verification has passed (it reads only the record); now the caller
        // goes away before the transition.
        let snapshot = slot.pending_record("r1").expect("still pending");
        assert_eq!(snapshot.request_id, "r1");
        drop(theirs);
        assert!(matches!(slot.take_running("r1", &Value::Null), Taken::Gone));
        assert!(slot.withdraw("r1"));
        assert_eq!(fake.runs.load(Ordering::SeqCst), 0);
        assert!(slot.pending_card().is_none());
        assert!(!matches!(slot.lock().state, SlotState::Running { .. }));
    }

    /// Rule: silence is not a hang-up, data waiting is not a hang-up, a
    /// half-close is.
    #[test]
    fn hung_up_reads_only_a_close_or_a_half_close() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        assert!(!hung_up(&ours));
        std::io::Write::write_all(&mut theirs, b"x").unwrap();
        assert!(!hung_up(&ours));
        theirs.shutdown(std::net::Shutdown::Write).unwrap();
        assert!(hung_up(&ours));
        let (ours, theirs) = UnixStream::pair().unwrap();
        drop(theirs);
        assert!(hung_up(&ours));
    }

    /// Rule: once the child has exited, its output is awaited only for the
    /// grace period. A pipe held open by a process left behind is cut there,
    /// with what arrived kept and marked.
    ///
    /// Mutation: in `Captured::collect`, wait for the pipe's end without a
    /// bound. Run: `capture` returns only when the background process ends,
    /// with `truncated` false, and the assertions fail.
    #[test]
    fn output_held_open_after_exit_is_cut_after_the_grace() {
        let argv: Vec<String> = ["sh", "-c", "echo hi; sleep 20 &"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let runner = ProcessRunner {
            output_grace: Duration::from_millis(200),
        };
        let started = Instant::now();
        let out = runner.capture(&argv, Duration::from_secs(10)).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(out.exit_code, Some(0));
        assert_eq!(out.stdout, b"hi\n");
        assert!(out.truncated);
    }

    /// Rule: the moment an approval takes the slot to running, and before
    /// the command is handed to the runner, a `running` result is published
    /// for it; while it runs a new card connection is offered that result,
    /// and once it ends nothing is.
    ///
    /// Mutation: drop the `publish(.., Running, ..)` in `take_running`. Run:
    /// the subscriber holds nothing after the transition. Second mutation:
    /// make `running_result` return `None`. Run: the replay assertion fails.
    #[test]
    fn taking_the_slot_publishes_running_before_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).unwrap());
        let key = ed25519_dalek::SigningKey::from_bytes(&[6u8; 32]);
        let fingerprint = store
            .trust_candidate(&hex::encode(key.verifying_key().as_bytes()))
            .unwrap();
        store.promote_candidate(&fingerprint).unwrap();
        let payload = {
            use base64::Engine as _;
            use ed25519_dalek::Signer as _;
            let rec = record("r1");
            let sig = key.sign(root_inner_string("r1", &rec.argv, &rec.cwd).as_bytes());
            json!({
                "action": "root_response",
                "request_id": "r1",
                "decision": "approve",
                "root_sig": base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
                "nonce": "n1",
                "issued_at": 1,
            })
        };
        let fake = Arc::new(Fake {
            runs: AtomicUsize::new(0),
            active: AtomicBool::new(false),
        });
        let slot = RootSlot::new(
            store,
            fake.clone(),
            RootConfig {
                session: Arc::new(Nobody),
                register_min_interval: Duration::ZERO,
                ..RootConfig::default()
            },
        );
        let (ours, _theirs) = UnixStream::pair().unwrap();
        slot.register(record("r1"), ours).unwrap();
        assert!(slot.running_result().is_none(), "pending is not running");
        let mut events = slot.subscribe();
        assert!(matches!(
            slot.take_running("r1", &payload),
            Taken::Running(_)
        ));
        let running = RootResult {
            request_id: "r1".to_string(),
            outcome: RootOutcome::Running,
            exit_code: None,
            message: String::new(),
        };
        assert_eq!(
            events.try_recv().ok(),
            Some(UpdaterToTun::RootResult(running.clone())),
            "running is published at the transition"
        );
        assert_eq!(fake.runs.load(Ordering::SeqCst), 0, "nothing has run yet");
        assert_eq!(slot.running_result(), Some(running));
        slot.finish(&record("r1"), RunOutput::default());
        assert!(
            slot.running_result().is_none(),
            "an ended run is not replayed"
        );
        match events.try_recv() {
            Ok(UpdaterToTun::RootResult(r)) => assert_eq!(r.outcome, RootOutcome::Ran),
            other => panic!("expected the final result, got {other:?}"),
        }
    }

    /// Rule: an id taken once is never taken again, even if the slot were
    /// somehow to hold it as pending a second time.
    ///
    /// Mutation: drop the `used` check in `take_running`. Run: the second
    /// take returns `Running`.
    #[test]
    fn an_id_is_taken_at_most_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).unwrap());
        let key = ed25519_dalek::SigningKey::from_bytes(&[5u8; 32]);
        let fingerprint = store
            .trust_candidate(&hex::encode(key.verifying_key().as_bytes()))
            .unwrap();
        store.promote_candidate(&fingerprint).unwrap();
        let payload = {
            use base64::Engine as _;
            use ed25519_dalek::Signer as _;
            let rec = record("r1");
            let sig = key.sign(root_inner_string("r1", &rec.argv, &rec.cwd).as_bytes());
            json!({
                "action": "root_response",
                "request_id": "r1",
                "decision": "approve",
                "root_sig": base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
                "nonce": "n1",
                "issued_at": 1,
            })
        };
        let fake = Arc::new(Fake {
            runs: AtomicUsize::new(0),
            active: AtomicBool::new(false),
        });
        let slot = RootSlot::new(
            store,
            fake,
            RootConfig {
                session: Arc::new(Nobody),
                register_min_interval: Duration::ZERO,
                ..RootConfig::default()
            },
        );
        let (ours, _theirs) = UnixStream::pair().unwrap();
        slot.register(record("r1"), ours).unwrap();
        assert!(matches!(
            slot.take_running("r1", &payload),
            Taken::Running(_)
        ));
        slot.finish(&record("r1"), RunOutput::default());
        let (ours, _theirs2) = UnixStream::pair().unwrap();
        slot.register(record("r1"), ours).unwrap();
        assert!(matches!(
            slot.take_running("r1", &payload),
            Taken::NotPending
        ));
    }
}
